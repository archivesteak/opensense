; OpenSense NSIS installer template (for cargo-packager).
;
; Based on cargo-packager's default template, adapted so upgrading from the C# releases (v0.1.0-v0.3.6) and future
; Rust releases is clean in both interactive and silent modes:
; - Falls back to HKLM\...\Uninstall\OpenSense\InstallLocation when MANUPRODUCTKEY is absent (C# releases).
; - Runs the previous version's uninstaller cleanly before installing (silently in both GUI and /S modes), preserving
;   settings, logs, shortcut choices and the user's start-with-Windows choice, and removing all ~368 C#/.NET files and
;   C#'s legacy notification registration.
; - Finishes setup (`OpenSense.exe --setup`) inside the installer so PawnIO and the OpenSense service are always
;   registered and running even on headless `/S` installs or when "Run OpenSense" is unchecked.
; - Accepts both `/R` and C#'s `/Relaunch` (and `/NS` or `/NoShortcuts`), launching OpenSense unelevated via Explorer.

!if "{{compression}}" == ""
  SetCompressor /SOLID lzma
!else
  SetCompressor /SOLID "{{compression}}"
!endif

Unicode true
ManifestDPIAware true
ManifestSupportedOS all

!include MUI2.nsh
!include FileFunc.nsh
!include x64.nsh
!include WordFunc.nsh
!include "FileAssociation.nsh"

!define MANUFACTURER "{{manufacturer}}"
!define PRODUCTNAME "{{product_name}}"
!define VERSION "{{version}}"
!define VERSIONWITHBUILD "{{version_with_build}}"
!define SHORTDESCRIPTION "{{short_description}}"
!define INSTALLMODE "{{install_mode}}"
!define LICENSE "{{license}}"
!define INSTALLERICON "{{installer_icon}}"
!define SIDEBARIMAGE "{{sidebar_image}}"
!define HEADERIMAGE "{{header_image}}"
!define MAINBINARYNAME "{{main_binary_name}}"
!define MAINBINARYSRCPATH "{{main_binary_path}}"
!define IDENTIFIER "{{identifier}}"
!define COPYRIGHT "{{copyright}}"
!define OUTFILE "{{out_file}}"
!define ARCH "{{arch}}"
!define PLUGINSPATH "{{additional_plugins_path}}"
!define ALLOWDOWNGRADES "{{allow_downgrades}}"
!define DISPLAYLANGUAGESELECTOR "{{display_language_selector}}"
!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCTNAME}"
!define MANUPRODUCTKEY "Software\${MANUFACTURER}\${PRODUCTNAME}"
!define UNINSTALLERSIGNCOMMAND "{{uninstaller_sign_cmd}}"
!define ESTIMATEDSIZE "{{estimated_size}}"

Name "${PRODUCTNAME}"
BrandingText "${COPYRIGHT}"
OutFile "${OUTFILE}"

VIProductVersion "${VERSIONWITHBUILD}"
VIAddVersionKey "ProductName" "${PRODUCTNAME}"
VIAddVersionKey "FileDescription" "${SHORTDESCRIPTION}"
VIAddVersionKey "LegalCopyright" "${COPYRIGHT}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

; Plugins path, currently exists for linux only
!if "${PLUGINSPATH}" != ""
    !addplugindir "${PLUGINSPATH}"
!endif

!if "${UNINSTALLERSIGNCOMMAND}" != ""
  !uninstfinalize '${UNINSTALLERSIGNCOMMAND}'
!endif

; Handle install mode, `perUser`, `perMachine` or `both`
!if "${INSTALLMODE}" == "perMachine"
  RequestExecutionLevel admin
!endif

!if "${INSTALLMODE}" == "currentUser"
  RequestExecutionLevel user
!endif

!if "${INSTALLMODE}" == "both"
  !define MULTIUSER_MUI
  !define MULTIUSER_INSTALLMODE_INSTDIR "${PRODUCTNAME}"
  !define MULTIUSER_INSTALLMODE_COMMANDLINE
  !if "${ARCH}" == "x64"
    !define MULTIUSER_USE_PROGRAMFILES64
  !else if "${ARCH}" == "arm64"
    !define MULTIUSER_USE_PROGRAMFILES64
  !endif
  !define MULTIUSER_INSTALLMODE_DEFAULT_REGISTRY_KEY "${UNINSTKEY}"
  !define MULTIUSER_INSTALLMODE_DEFAULT_REGISTRY_VALUENAME "CurrentUser"
  !define MULTIUSER_INSTALLMODEPAGE_SHOWUSERNAME
  !define MULTIUSER_INSTALLMODE_FUNCTION RestorePreviousInstallLocation
  !define MULTIUSER_EXECUTIONLEVEL Highest
  !include MultiUser.nsh
!endif

; installer icon
!if "${INSTALLERICON}" != ""
  !define MUI_ICON "${INSTALLERICON}"
  !define MUI_UNICON "${INSTALLERICON}"
!endif

; installer sidebar image
!if "${SIDEBARIMAGE}" != ""
  !define MUI_WELCOMEFINISHPAGE_BITMAP "${SIDEBARIMAGE}"
!endif

; installer header image
!if "${HEADERIMAGE}" != ""
  !define MUI_HEADERIMAGE
  !define MUI_HEADERIMAGE_BITMAP "${HEADERIMAGE}"
!endif

; Define registry key to store installer language
!define MUI_LANGDLL_REGISTRY_ROOT "HKCU"
!define MUI_LANGDLL_REGISTRY_KEY "${MANUPRODUCTKEY}"
!define MUI_LANGDLL_REGISTRY_VALUENAME "Installer Language"

; Track previous installation details detected in .onInit before anything changes them.
Var HadExistingInstall
Var PrevInstallDir
Var PrevUninstallString
Var PrevStartMenuFolder
Var IsLegacyCSharp
Var HadStartMenuShortcut
Var HadDesktopShortcut
Var HadAutostart
Var AlreadyUninstalledOld
Var IsUpdateUninstall

; Installer pages, must be ordered as they appear
; 1. Welcome Page
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_WELCOME

; 2. License Page (if defined)
!if "${LICENSE}" != ""
  !define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
  !insertmacro MUI_PAGE_LICENSE "${LICENSE}"
!endif

; 3. Install mode (if it is set to `both`)
!if "${INSTALLMODE}" == "both"
  !define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
  !insertmacro MULTIUSER_PAGE_INSTALLMODE
!endif

; 4. Custom page to ask user if they want to reinstall/uninstall when a previous installation exists
Var ReinstallPageCheck
Page custom PageReinstall PageLeaveReinstall
Function PageReinstall
  ; Check if there is an existing installation, if not, skip the reinstall page
  ReadRegStr $R0 SHCTX "${UNINSTKEY}" ""
  ReadRegStr $R1 SHCTX "${UNINSTKEY}" "UninstallString"
  ${IfThen} "$R0$R1" == "" ${|} Abort ${|}

  ; Compare this installer version with the existing installation
  StrCpy $R4 "$(older)"
  ReadRegStr $R0 SHCTX "${UNINSTKEY}" "DisplayVersion"
  ${IfThen} $R0 == "" ${|} StrCpy $R4 "$(unknown)" ${|}

  nsis_tauri_utils::SemverCompare "${VERSION}" $R0
  Pop $R0
  ; Reinstalling the same version
  ${If} $R0 == 0
    StrCpy $R1 "$(alreadyInstalledLong)"
    StrCpy $R2 "$(addOrReinstall)"
    StrCpy $R3 "$(uninstallApp)"
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(chooseMaintenanceOption)"
    StrCpy $R5 "2"
  ; Upgrading
  ${ElseIf} $R0 == 1
    StrCpy $R1 "$(olderOrUnknownVersionInstalled)"
    StrCpy $R2 "$(uninstallBeforeInstalling)"
    StrCpy $R3 "$(dontUninstall)"
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(choowHowToInstall)"
    StrCpy $R5 "1"
  ; Downgrading
  ${ElseIf} $R0 == -1
    StrCpy $R1 "$(newerVersionInstalled)"
    StrCpy $R2 "$(uninstallBeforeInstalling)"
    !if "${ALLOWDOWNGRADES}" == "true"
      StrCpy $R3 "$(dontUninstall)"
    !else
      StrCpy $R3 "$(dontUninstallDowngrade)"
    !endif
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(choowHowToInstall)"
    StrCpy $R5 "1"
  ${Else}
    Abort
  ${EndIf}

  Call SkipIfPassive

  nsDialogs::Create 1018
  Pop $R4
  ${IfThen} $(^RTL) == 1 ${|} nsDialogs::SetRTL $(^RTL) ${|}

  ${NSD_CreateLabel} 0 0 100% 24u $R1
  Pop $R1

  ${NSD_CreateRadioButton} 30u 50u -30u 8u $R2
  Pop $R2
  ${NSD_OnClick} $R2 PageReinstallUpdateSelection

  ${NSD_CreateRadioButton} 30u 70u -30u 8u $R3
  Pop $R3
  ; Disable "Do not uninstall" when downgrades are disabled, or when replacing a legacy C# install
  ; (leaving ~368 C#/.NET files behind would permanently orphan them from future uninstalls).
  !if "${ALLOWDOWNGRADES}" == "false"
    ${IfThen} $R0 == -1 ${|} EnableWindow $R3 0 ${|}
  !endif
  ${If} $IsLegacyCSharp == 1
  ${AndIf} $R5 == "1"
    EnableWindow $R3 0
    StrCpy $ReinstallPageCheck 1
  ${EndIf}
  ${NSD_OnClick} $R3 PageReinstallUpdateSelection

  ${If} $ReinstallPageCheck != 2
    SendMessage $R2 ${BM_SETCHECK} ${BST_CHECKED} 0
  ${Else}
    SendMessage $R3 ${BM_SETCHECK} ${BST_CHECKED} 0
  ${EndIf}

  ${NSD_SetFocus} $R2
  nsDialogs::Show
FunctionEnd

Function PageReinstallUpdateSelection
  ${NSD_GetState} $R2 $R1
  ${If} $R1 == ${BST_CHECKED}
    StrCpy $ReinstallPageCheck 1
  ${Else}
    StrCpy $ReinstallPageCheck 2
  ${EndIf}
FunctionEnd

Function PageLeaveReinstall
  ${NSD_GetState} $R2 $R1

  ; $R5 == "1" -> different version ($R1 == 1 means uninstall before installing)
  ; $R5 == "2" -> same version ($R1 == 1 means reinstall, $R1 == 0 means uninstall)
  StrCmp $R5 "1" 0 +2
    StrCmp $R1 "1" reinst_uninstall reinst_done
  StrCmp $R1 "1" reinst_done

  reinst_uninstall:
    HideWindow
    ClearErrors

    StrCpy $4 $PrevInstallDir
    StrCpy $R1 $PrevUninstallString
    ${If} $R1 == ""
      ReadRegStr $R1 SHCTX "${UNINSTKEY}" "UninstallString"
    ${EndIf}

    ; Unquoted uninstaller path in $R2; derive $4 from it if both registry locations were empty.
    Push $R1
    Call CleanPath
    Pop $R2
    ${If} $4 == ""
    ${AndIf} $R2 != ""
      ${GetParent} $R2 $4
    ${EndIf}

    ${If} $R2 == ""
    ${OrIfNot} ${FileExists} $R2
      BringToFront
      MessageBox MB_ICONEXCLAMATION "$(unableToUninstall)"
      Abort
    ${EndIf}

    ${If} $IsLegacyCSharp == 1
      ; C# Uninstall.exe does not understand /P and would prompt interactively; /S keeps settings and logs
      ; (/SD IDNO) and omitting /Update cleans up C#'s legacy random-GUID toast registration.
      ExecWait '"$R2" /S _?=$4' $0
    ${ElseIf} $R5 == "2"
      ; Same version and the user chose Uninstall: run the uninstaller interactively.
      ExecWait '"$R2" _?=$4' $0
    ${Else}
      ; Upgrading/downgrading a Rust install: silently remove old files while keeping service, autostart,
      ; notifications, and user data.
      ExecWait '"$R2" /S /Update _?=$4' $0
    ${EndIf}

    BringToFront

    ${IfThen} ${Errors} ${|} StrCpy $0 2 ${|}

    ${If} $0 <> 0
    ${OrIf} ${FileExists} "$4\${MAINBINARYNAME}.exe"
      ${If} $0 = 1 ; User aborted uninstaller
        StrCmp $R5 "2" 0 +2
          Quit
        Abort
      ${EndIf}
      MessageBox MB_ICONEXCLAMATION "$(unableToUninstall)"
      Abort
    ${Else}
      ; A running uninstaller cannot delete itself.
      Delete $R2
      RMDir "$4"
      StrCpy $AlreadyUninstalledOld 1
      ${If} $R5 == "2"
        Quit
      ${EndIf}
    ${EndIf}
  reinst_done:
FunctionEnd

; 5. Choose install directory page
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_DIRECTORY

; 6. Start menu shortcut page
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!define MUI_STARTMENUPAGE_REGISTRY_ROOT "SHCTX"
!define MUI_STARTMENUPAGE_REGISTRY_KEY "${MANUPRODUCTKEY}"
!define MUI_STARTMENUPAGE_REGISTRY_VALUENAME "Start Menu Folder"
Var AppStartMenuFolder
!insertmacro MUI_PAGE_STARTMENU Application $AppStartMenuFolder

; 7. Installation page
!insertmacro MUI_PAGE_INSTFILES

; 8. Finish page
!define MUI_FINISHPAGE_NOAUTOCLOSE
; Use the Show Readme checkbox as "Create desktop shortcut"
!define MUI_FINISHPAGE_SHOWREADME
!define MUI_FINISHPAGE_SHOWREADME_TEXT "$(createDesktop)"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION CreateDesktopShortcut
; Launch OpenSense unelevated as the signed-in user
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION LaunchApp
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!define MUI_PAGE_CUSTOMFUNCTION_SHOW FinishPageShow
!insertmacro MUI_PAGE_FINISH

; Uninstaller Pages
; 1. Confirm uninstall page
{{#if appdata_paths}}
Var DeleteAppDataCheckbox
Var DeleteAppDataCheckboxState
!define /ifndef WS_EX_LAYOUTRTL 0x00400000
!define MUI_PAGE_CUSTOMFUNCTION_SHOW un.ConfirmShow
Function un.ConfirmShow
    FindWindow $1 "#32770" "" $HWNDPARENT ; Find inner dialog
    ${If} $(^RTL) == 1
      System::Call 'USER32::CreateWindowEx(i${__NSD_CheckBox_EXSTYLE}|${WS_EX_LAYOUTRTL},t"${__NSD_CheckBox_CLASS}",t "$(deleteAppData)",i${__NSD_CheckBox_STYLE},i 50,i 100,i 400, i 25,i$1,i0,i0,i0)i.s'
    ${Else}
      System::Call 'USER32::CreateWindowEx(i${__NSD_CheckBox_EXSTYLE},t"${__NSD_CheckBox_CLASS}",t "$(deleteAppData)",i${__NSD_CheckBox_STYLE},i 0,i 100,i 400, i 25,i$1,i0,i0,i0)i.s'
    ${EndIf}
    Pop $DeleteAppDataCheckbox
    SendMessage $HWNDPARENT ${WM_GETFONT} 0 0 $1
    SendMessage $DeleteAppDataCheckbox ${WM_SETFONT} $1 1
FunctionEnd
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE un.ConfirmLeave
Function un.ConfirmLeave
    SendMessage $DeleteAppDataCheckbox ${BM_GETCHECK} 0 0 $DeleteAppDataCheckboxState
FunctionEnd
{{/if}}
!insertmacro MUI_UNPAGE_CONFIRM

; 2. Uninstalling Page
!insertmacro MUI_UNPAGE_INSTFILES

; Languages
{{#each languages}}
!insertmacro MUI_LANGUAGE "{{this}}"
{{/each}}
!insertmacro MUI_RESERVEFILE_LANGDLL
{{#each language_files}}
  !include "{{this}}"
{{/each}}

; NSIS picks a language by primary language ID without checking script: ensure Chinese gets the script its region uses
; and Croatian/Bosnian/Latin Serbian do not fall back to Cyrillic Serbian.
!macro SettleLanguage
  System::Call 'kernel32::GetUserDefaultUILanguage() i .r0'
  IntOp $1 $0 & 0x3FF
  ${If} $1 = 0x04
    ${If} $0 = 0x0804
    ${OrIf} $0 = 0x1004
      StrCpy $LANGUAGE ${LANG_SIMPCHINESE}
    ${Else}
      StrCpy $LANGUAGE ${LANG_TRADCHINESE}
    ${EndIf}
  ${ElseIf} $1 = 0x1A
    ${If} $0 = 0x0C1A
    ${OrIf} $0 = 0x1C1A
    ${OrIf} $0 = 0x281A
    ${OrIf} $0 = 0x301A
      StrCpy $LANGUAGE ${LANG_SERBIAN}
    ${Else}
      StrCpy $LANGUAGE ${LANG_ENGLISH}
    ${EndIf}
  ${EndIf}
!macroend

!macro SetContext
  !if "${INSTALLMODE}" == "currentUser"
    SetShellVarContext current
  !else if "${INSTALLMODE}" == "perMachine"
    SetShellVarContext all
  !endif

  ${If} ${RunningX64}
    !if "${ARCH}" == "x64"
      SetRegView 64
    !else if "${ARCH}" == "arm64"
      SetRegView 64
    !else
      SetRegView 32
    !endif
  ${EndIf}
!macroend

; Strips surrounding quotes and any trailing backslash from the path on top of the stack.
Function CleanPath
  Exch $0
  Push $1
  StrCpy $1 $0 1
  ${If} $1 == '"'
    StrCpy $0 $0 "" 1
  ${EndIf}
  StrCpy $1 $0 1 -1
  ${If} $1 == '"'
    StrCpy $0 $0 -1
  ${EndIf}
  StrCpy $1 $0 1 -1
  ${If} $1 == '\'
    StrCpy $0 $0 -1
  ${EndIf}
  Pop $1
  Exch $0
FunctionEnd

Var PassiveMode
Function .onInit
  !insertmacro SettleLanguage

  ClearErrors
  ${GetOptions} $CMDLINE "/P" $PassiveMode
  IfErrors +2 0
    StrCpy $PassiveMode 1

  !if "${DISPLAYLANGUAGESELECTOR}" == "true"
    !insertmacro MUI_LANGDLL_DISPLAY
  !endif

  !insertmacro SetContext

  ; Inspect any existing installation (Rust or legacy C#) before setting $INSTDIR or uninstalling it.
  ReadRegStr $PrevUninstallString SHCTX "${UNINSTKEY}" "UninstallString"
  ReadRegStr $PrevInstallDir SHCTX "${MANUPRODUCTKEY}" ""
  Push $PrevInstallDir
  Call CleanPath
  Pop $PrevInstallDir

  ${If} $PrevInstallDir == ""
    ; Legacy C# releases wrote InstallLocation under Uninstall\OpenSense and never wrote MANUPRODUCTKEY.
    ReadRegStr $PrevInstallDir SHCTX "${UNINSTKEY}" "InstallLocation"
    Push $PrevInstallDir
    Call CleanPath
    Pop $PrevInstallDir
    ${If} $PrevInstallDir != ""
    ${OrIf} $PrevUninstallString != ""
      StrCpy $IsLegacyCSharp 1
    ${EndIf}
  ${EndIf}

  ; If the folder still contains .NET's deps file (e.g. a prior overwrite over C#), treat it as legacy C# too.
  ${If} $PrevInstallDir != ""
  ${AndIf} ${FileExists} "$PrevInstallDir\OpenSense.deps.json"
    StrCpy $IsLegacyCSharp 1
  ${EndIf}

  ${If} $PrevInstallDir != ""
  ${OrIf} $PrevUninstallString != ""
    StrCpy $HadExistingInstall 1

    ; Snapshot the user's Start Menu folder, shortcuts, and autostart before any uninstall touches them.
    ReadRegStr $PrevStartMenuFolder SHCTX "${MANUPRODUCTKEY}" "Start Menu Folder"
    ${If} $PrevStartMenuFolder != ""
    ${AndIf} ${FileExists} "$SMPROGRAMS\$PrevStartMenuFolder\${PRODUCTNAME}.lnk"
      StrCpy $HadStartMenuShortcut 1
      StrCpy $AppStartMenuFolder $PrevStartMenuFolder
    ${ElseIf} ${FileExists} "$SMPROGRAMS\${PRODUCTNAME}\${PRODUCTNAME}.lnk"
      StrCpy $HadStartMenuShortcut 1
      StrCpy $PrevStartMenuFolder "${PRODUCTNAME}"
      StrCpy $AppStartMenuFolder "${PRODUCTNAME}"
    ${ElseIf} ${FileExists} "$SMPROGRAMS\${PRODUCTNAME}.lnk"
      StrCpy $HadStartMenuShortcut 1
      StrCpy $PrevStartMenuFolder ""
    ${EndIf}

    ${If} ${FileExists} "$DESKTOP\${PRODUCTNAME}.lnk"
      StrCpy $HadDesktopShortcut 1
    ${EndIf}

    ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}"
    ${If} $0 != ""
      StrCpy $HadAutostart 1
    ${EndIf}
  ${EndIf}

  ${If} $INSTDIR == ""
    ; Set default install location
    !if "${INSTALLMODE}" == "perMachine"
      ${If} ${RunningX64}
        !if "${ARCH}" == "x64"
          StrCpy $INSTDIR "$PROGRAMFILES64\${PRODUCTNAME}"
        !else if "${ARCH}" == "arm64"
          StrCpy $INSTDIR "$PROGRAMFILES64\${PRODUCTNAME}"
        !else
          StrCpy $INSTDIR "$PROGRAMFILES\${PRODUCTNAME}"
        !endif
      ${Else}
        StrCpy $INSTDIR "$PROGRAMFILES\${PRODUCTNAME}"
      ${EndIf}
    !else if "${INSTALLMODE}" == "currentUser"
      StrCpy $INSTDIR "$LOCALAPPDATA\${PRODUCTNAME}"
    !endif

    Call RestorePreviousInstallLocation
  ${EndIf}

  !if "${INSTALLMODE}" == "both"
    !insertmacro MULTIUSER_INIT
  !endif
FunctionEnd

Section EarlyChecks
  ; Abort silent installer if downgrades are disabled and an installed version is newer.
  !if "${ALLOWDOWNGRADES}" == "false"
  IfSilent 0 silent_downgrades_done
    ReadRegStr $R0 SHCTX "${UNINSTKEY}" "DisplayVersion"
    ${If} $R0 != ""
      nsis_tauri_utils::SemverCompare "${VERSION}" $R0
      Pop $R0
      ${If} $R0 == -1
        System::Call 'kernel32::AttachConsole(i -1)i.r0'
        ${If} $0 != 0
          System::Call 'kernel32::GetStdHandle(i -11)i.r0'
          System::call 'kernel32::SetConsoleTextAttribute(i r0, i 0x0004)' ; set red color
          FileWrite $0 "$(silentDowngrades)"
        ${EndIf}
        Abort
      ${EndIf}
    ${EndIf}
  silent_downgrades_done:
  !endif
SectionEnd

Section PreInstall
  ; In silent/passive mode PageReinstall was skipped; uninstall any existing installation cleanly here so
  ; removed files (especially the ~368 C#/.NET files) never linger on disk. (GUI mode handles this in
  ; PageLeaveReinstall so the user's choice there is respected.)
  IfSilent preinstall_uninstall 0
  ${If} $PassiveMode == 1
    Goto preinstall_uninstall
  ${EndIf}
  Goto preinstall_stop

  preinstall_uninstall:
  ${If} $AlreadyUninstalledOld != 1
  ${AndIf} $PrevUninstallString != ""
    Push $PrevUninstallString
    Call CleanPath
    Pop $R2
    StrCpy $4 $PrevInstallDir
    ${If} $4 == ""
    ${AndIf} $R2 != ""
      ${GetParent} $R2 $4
    ${EndIf}
    ${If} $R2 != ""
    ${AndIf} $4 != ""
    ${AndIf} ${FileExists} $R2
      ${If} $IsLegacyCSharp == 1
        ExecWait '"$R2" /S _?=$4' $0
      ${Else}
        ExecWait '"$R2" /S /Update _?=$4' $0
      ${EndIf}
      Delete $R2
      RMDir "$4"
      StrCpy $AlreadyUninstalledOld 1
    ${EndIf}
  ${EndIf}

  preinstall_stop:
  ; Fallback: close OpenSense cleanly and stop the service so its files can be replaced.
  ${If} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --exit'
  ${EndIf}
  nsExec::Exec '"$SYSDIR\net.exe" stop OpenSense'
  Pop $0
SectionEnd

{{#if preinstall_section}}
{{unescape_newlines preinstall_section}}
{{/if}}

!macro CheckIfAppIsRunning
  nsis_tauri_utils::FindProcess "${MAINBINARYNAME}.exe"
  Pop $R0
  ${If} $R0 = 0
      IfSilent kill 0
      ${IfThen} $PassiveMode != 1 ${|} MessageBox MB_OKCANCEL "$(appRunningOkKill)" IDOK kill IDCANCEL cancel ${|}
      kill:
        nsis_tauri_utils::KillProcess "${MAINBINARYNAME}.exe"
        Pop $R0
        Sleep 500
        ${If} $R0 = 0
          Goto app_check_done
        ${Else}
          IfSilent silent ui
          silent:
            System::Call 'kernel32::AttachConsole(i -1)i.r0'
            ${If} $0 != 0
              System::Call 'kernel32::GetStdHandle(i -11)i.r0'
              System::call 'kernel32::SetConsoleTextAttribute(i r0, i 0x0004)' ; set red color
              FileWrite $0 "$(appRunning)$\n"
            ${EndIf}
            Abort
          ui:
            Abort "$(failedToKillApp)"
        ${EndIf}
      cancel:
        Abort "$(appRunning)"
  ${EndIf}
  app_check_done:
!macroend

Section Install
  SetOutPath $INSTDIR

  !insertmacro CheckIfAppIsRunning

  ; Copy main executable
  File "${MAINBINARYSRCPATH}"

  ; Create resources directory structure
  {{#each resources_dirs}}
    CreateDirectory "$INSTDIR\\{{this}}"
  {{/each}}

  ; Copy resources
  {{#each resources}}
    File /a "/oname={{this}}" "{{@key}}"
  {{/each}}

  ; Copy external binaries
  {{#each binaries}}
    File /a "/oname={{this}}" "{{@key}}"
  {{/each}}

  ; Create file associations
  {{#each file_associations as |association| ~}}
    {{#each association.extensions as |ext| ~}}
       !insertmacro APP_ASSOCIATE "{{ext}}" "{{or association.name ext}}" "{{association-description association.description ext}}" "$INSTDIR\${MAINBINARYNAME}.exe,0" "Open with ${PRODUCTNAME}" "$INSTDIR\${MAINBINARYNAME}.exe $\"%1$\""
    {{/each}}
  {{/each}}

  ; Register deep links
  {{#each deep_link_protocols as |protocol| ~}}
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}" "URL Protocol" ""
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}" "" "URL:${BUNDLEID} protocol"
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}\DefaultIcon" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0"
    WriteRegStr SHCTX "Software\Classes\\{{protocol}}\shell\open\command" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
  {{/each}}

  ; Create uninstaller
  WriteUninstaller "$INSTDIR\uninstall.exe"

  ; Save $INSTDIR in registry for future installations
  WriteRegStr SHCTX "${MANUPRODUCTKEY}" "" $INSTDIR

  !if "${INSTALLMODE}" == "both"
    WriteRegStr SHCTX "${UNINSTKEY}" $MultiUser.InstallMode 1
  !endif

  ; Registry information for add/remove programs
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayName" "${PRODUCTNAME}"
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayIcon" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0"
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr SHCTX "${UNINSTKEY}" "Publisher" "${MANUFACTURER}"
  WriteRegStr SHCTX "${UNINSTKEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr SHCTX "${UNINSTKEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegStr SHCTX "${UNINSTKEY}" "QuietUninstallString" "$\"$INSTDIR\uninstall.exe$\" /S"
  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoModify" "1"
  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoRepair" "1"
  WriteRegDWORD SHCTX "${UNINSTKEY}" "EstimatedSize" "${ESTIMATEDSIZE}"

  ; Shortcuts: GUI uses MUI_PAGE_STARTMENU (and the Finish page for Desktop); silent/passive preserves existing
  ; shortcuts on updates and respects /NS or /NoShortcuts on fresh installs.
  IfSilent silent_shortcuts 0
  ${If} $PassiveMode == 1
    Goto silent_shortcuts
  ${EndIf}
  !insertmacro MUI_STARTMENU_WRITE_BEGIN Application
    Call CreateStartMenuShortcut
  !insertmacro MUI_STARTMENU_WRITE_END
  Goto shortcuts_done

  silent_shortcuts:
    ${If} $HadExistingInstall == 1
      ${If} $HadStartMenuShortcut == 1
        StrCpy $AppStartMenuFolder $PrevStartMenuFolder
        Call CreateStartMenuShortcut
        ${If} $AppStartMenuFolder != ""
          WriteRegStr SHCTX "${MANUPRODUCTKEY}" "Start Menu Folder" $AppStartMenuFolder
        ${Else}
          DeleteRegValue SHCTX "${MANUPRODUCTKEY}" "Start Menu Folder"
        ${EndIf}
      ${EndIf}
      ${If} $HadDesktopShortcut == 1
        Call CreateDesktopShortcut
      ${EndIf}
    ${Else}
      ClearErrors
      ${GetOptions} $CMDLINE "/NS" $R0
      IfErrors 0 shortcuts_done
      ClearErrors
      ${GetOptions} $CMDLINE "/NoShortcuts" $R0
      IfErrors 0 shortcuts_done
        StrCpy $AppStartMenuFolder ""
        Call CreateDesktopShortcut
        Call CreateStartMenuShortcut
    ${EndIf}
  shortcuts_done:

  ; Finish installation: install PawnIO if missing, register and start the OpenSense service,
  ; and enable or preserve starting at sign-in.
  StrCpy $R0 "--setup"
  IfSilent 0 +2
    StrCpy $R0 "$R0 --silent"
  ${If} $HadExistingInstall == 1
  ${AndIf} $HadAutostart != 1
    StrCpy $R0 "$R0 --no-autostart"
  ${EndIf}
  ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" $R0' $0
  ${If} $HadExistingInstall == 1
  ${AndIf} $HadAutostart == 1
    ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --enable-autostart'
  ${EndIf}

  ; Auto close this page for passive mode
  ${IfThen} $PassiveMode == 1 ${|} SetAutoClose true ${|}
SectionEnd

Function .onInstSuccess
  ; Launch OpenSense when `/R` or C#'s `/Relaunch` is passed to a silent/passive install.
  IfSilent check_r_flag 0
  ${IfThen} $PassiveMode == 1 ${|} Goto check_r_flag ${|}
  Goto run_done
  check_r_flag:
    ClearErrors
    ${GetOptions} $CMDLINE "/Relaunch" $R0
    IfErrors 0 do_launch
    ClearErrors
    ${GetOptions} $CMDLINE "/R" $R0
    IfErrors run_done 0
  do_launch:
    Call LaunchApp
  run_done:
FunctionEnd

Function un.onInit
  !insertmacro SettleLanguage
  !insertmacro SetContext

  !if "${INSTALLMODE}" == "both"
    !insertmacro MULTIUSER_UNINIT
  !endif

  !insertmacro MUI_UNGETLANGUAGE

  ClearErrors
  ${GetOptions} $CMDLINE "/Update" $R0
  IfErrors +2 0
    StrCpy $IsUpdateUninstall 1
FunctionEnd

; Removes a resource directory and any empty intermediate parents under $INSTDIR (stopping at $INSTDIR).
Function un.RemoveResourceDir
  Exch $0
  Push $1
  ${Do}
    RMDir /REBOOTOK "$0"
    ${GetParent} "$0" $1
    ${If} $1 == ""
    ${OrIf} $1 == "$INSTDIR"
    ${OrIf} $1 == "$0"
      ${ExitDo}
    ${EndIf}
    StrCpy $0 $1
  ${Loop}
  Pop $1
  Pop $0
FunctionEnd

Section Uninstall
  ; Close running OpenSense cleanly and stop (or remove) the service before deleting files.
  ${If} $IsUpdateUninstall == 1
    ; Updating in place: keep the service registration, autostart, notification settings, and user data.
    ${If} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
      ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --exit'
    ${EndIf}
    nsExec::Exec '"$SYSDIR\net.exe" stop OpenSense'
    Pop $0
  ${Else}
    ${If} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
      ${If} $DeleteAppDataCheckboxState == 1
        ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --uninstall --remove-data'
      ${Else}
        ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --uninstall'
      ${EndIf}
    ${Else}
      nsExec::Exec '"$SYSDIR\net.exe" stop OpenSense'
      Pop $0
      nsExec::Exec '"$SYSDIR\sc.exe" delete OpenSense'
      Pop $0
    ${EndIf}
  ${EndIf}

  !insertmacro CheckIfAppIsRunning

  ; Delete main executable
  Delete /REBOOTOK "$INSTDIR\${MAINBINARYNAME}.exe"

  ; Delete resources
  {{#each resources}}
    Delete /REBOOTOK "$INSTDIR\\{{this}}"
  {{/each}}

  ; Delete external binaries
  {{#each binaries}}
    Delete /REBOOTOK "$INSTDIR\\{{this}}"
  {{/each}}

  ; Delete app associations
  {{#each file_associations as |association| ~}}
    {{#each association.ext as |ext| ~}}
      !insertmacro APP_UNASSOCIATE "{{ext}}" "{{or association.name ext}}"
    {{/each}}
  {{/each}}

  ; Delete deep links
  {{#each deep_link_protocols as |protocol| ~}}
    ReadRegStr $R7 SHCTX "Software\Classes\\{{protocol}}\shell\open\command" ""
    !if $R7 == "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
      DeleteRegKey SHCTX "Software\Classes\\{{protocol}}"
    !endif
  {{/each}}

  ; Delete uninstaller
  Delete "$INSTDIR\uninstall.exe"

  ; Remove resource directories and any empty intermediate parents (e.g. Microsoft.UI.Xaml) under $INSTDIR.
  {{#each resources_dirs}}
  Push "$INSTDIR\\{{this}}"
  Call un.RemoveResourceDir
  {{/each}}
  RMDir /REBOOTOK "$INSTDIR"

  ; Remove start menu shortcuts (subfolder and top-level)
  !insertmacro MUI_STARTMENU_GETFOLDER Application $AppStartMenuFolder
  ${If} $AppStartMenuFolder != ""
    Delete "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk"
    RMDir "$SMPROGRAMS\$AppStartMenuFolder"
  ${EndIf}
  Delete "$SMPROGRAMS\${PRODUCTNAME}.lnk"

  ; Remove desktop shortcut
  Delete "$DESKTOP\${PRODUCTNAME}.lnk"

  ; Remove registry information for add/remove programs
  !if "${INSTALLMODE}" == "both"
    DeleteRegKey SHCTX "${UNINSTKEY}"
    DeleteRegKey SHCTX "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty SHCTX "Software\${MANUFACTURER}"
  !else if "${INSTALLMODE}" == "perMachine"
    DeleteRegKey HKLM "${UNINSTKEY}"
    DeleteRegKey HKLM "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty HKLM "Software\${MANUFACTURER}"
  !else
    DeleteRegKey HKCU "${UNINSTKEY}"
    DeleteRegKey HKCU "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty HKCU "Software\${MANUFACTURER}"
  !endif

  ${If} $IsUpdateUninstall != 1
    DeleteRegValue HKCU "${MANUPRODUCTKEY}" "Installer Language"
    DeleteRegKey /ifempty HKCU "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty HKCU "Software\${MANUFACTURER}"
  ${EndIf}

  ; Delete app data only on a full uninstall when the user checked the box
  {{#if appdata_paths}}
  ${If} $IsUpdateUninstall != 1
  ${AndIf} $DeleteAppDataCheckboxState == 1
      SetShellVarContext current
      {{#each appdata_paths}}
      RmDir /r "{{unescape_dollar_sign this}}"
      {{/each}}
  ${EndIf}
  {{/if}}

  ClearErrors
  ${GetOptions} $CMDLINE "/P" $R0
  IfErrors +2 0
    SetAutoClose true
SectionEnd

Function RestorePreviousInstallLocation
  ${If} $PrevInstallDir != ""
    StrCpy $INSTDIR $PrevInstallDir
  ${EndIf}
FunctionEnd

Function SkipIfPassive
  ${IfThen} $PassiveMode == 1 ${|} Abort ${|}
FunctionEnd

Function FinishPageShow
  ${If} $HadExistingInstall == 1
  ${AndIf} $HadDesktopShortcut != 1
    SendMessage $mui.FinishPage.ShowReadme ${BM_SETCHECK} ${BST_UNCHECKED} 0
  ${EndIf}
FunctionEnd

Function LaunchApp
  ; Setup runs as administrator and the app does not need to: Explorer starts it as the signed-in user.
  Exec '"$WINDIR\explorer.exe" "$INSTDIR\${MAINBINARYNAME}.exe"'
FunctionEnd

Function CreateDesktopShortcut
  CreateShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
  ApplicationID::Set "$DESKTOP\${PRODUCTNAME}.lnk" "${IDENTIFIER}"
FunctionEnd

Function CreateStartMenuShortcut
  ${If} $AppStartMenuFolder == ""
    CreateShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    ApplicationID::Set "$SMPROGRAMS\${PRODUCTNAME}.lnk" "${IDENTIFIER}"
  ${Else}
    CreateDirectory "$SMPROGRAMS\$AppStartMenuFolder"
    CreateShortcut "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    ApplicationID::Set "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "${IDENTIFIER}"
  ${EndIf}
FunctionEnd
