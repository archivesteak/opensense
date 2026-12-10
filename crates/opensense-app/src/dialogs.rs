//! The questions the app asks in a dialog over its window (C#'s MainWindow dialogs): one at a time, each with Cancel as
//! its close button and the C# app's titles, texts, buttons and default button. Whoever asks gets the answer back with
//! the model.

use std::collections::VecDeque;

use opensense_contract::hardware::GpuMode;
use windows_reactor::*;

use crate::app::{Model, Msg};
use crate::localization as l10n;
use crate::shell::window::MainWindow;

pub enum DialogKind {
    GpuSwitch(GpuMode),
    Calibration,
    Overclock,
    /// The BIOS supervisor password, which the BIOS asked for.
    BiosPassword {
        wrong: bool,
    },
    /// A new password for a BIOS password setting, typed twice.
    NewBiosPassword {
        setting: String,
        max_length: usize,
    },
    DangerousBiosFirst,
    DangerousBiosSecond,
    BiosPasswordSave {
        setting: String,
    },
    BiosDanger {
        name: String,
        value: String,
    },
    BiosDefaults {
        user: bool,
    },
    BootLogo {
        picture: Vec<u8>,
        turn_on_animation: bool,
    },
}

/// How a dialog was closed, with what was typed in it (a repeated password only has to match, so it stays behind).
#[derive(Clone, Debug)]
pub struct Answer {
    pub result: ContentDialogResult,
    pub first: String,
}

impl Answer {
    pub fn confirmed(&self) -> bool {
        self.result == ContentDialogResult::Primary
    }
}

type Continuation = Box<dyn FnOnce(&mut Model, Answer)>;

pub struct Dialog {
    pub id: u64,
    pub kind: DialogKind,
    pub first: String,
    pub second: String,
    then: Option<Continuation>,
}

#[derive(Default)]
pub struct Dialogs {
    pub open: Option<Dialog>,
    waiting: VecDeque<Dialog>,
    next_id: u64,
}

impl Dialogs {
    pub fn ask(&mut self, kind: DialogKind, then: impl FnOnce(&mut Model, Answer) + 'static) {
        self.next_id += 1;
        let dialog = Dialog {
            id: self.next_id,
            kind,
            first: String::new(),
            second: String::new(),
            then: Some(Box::new(then)),
        };
        if self.open.is_none() {
            self.open = Some(dialog);
        } else {
            self.waiting.push_back(dialog);
        }
    }

    pub fn set_text(&mut self, id: u64, second: bool, text: String) {
        if let Some(dialog) = self.open.as_mut().filter(|d| d.id == id) {
            if second {
                dialog.second = text;
            } else {
                dialog.first = text;
            }
        }
    }

    /// The open dialog closed: the next one opens, and the answer goes to whoever asked.
    pub fn closed(&mut self, id: u64, result: ContentDialogResult) -> Option<(Continuation, Answer)> {
        let mut dialog = self.open.take_if(|d| d.id == id)?;
        self.open = self.waiting.pop_front();
        let answer = Answer {
            result,
            first: std::mem::take(&mut dialog.first),
        };
        dialog.then.take().map(|then| (then, answer))
    }
}

/// The open dialog, for the window to show.
pub fn view(dialog: &Dialog, cx: &mut ViewContext<MainWindow>) -> ContentDialog {
    let id = dialog.id;
    let text = |message: String| -> View { TextBlock::new().text(message).text_wrapping(TextWrapping::Wrap).into() };
    let (title, content, primary, secondary, default, primary_enabled): (
        String,
        View,
        String,
        Option<String>,
        ContentDialogButton,
        bool,
    ) = match &dialog.kind {
        DialogKind::GpuSwitch(mode) => {
            let (title, message) = match mode {
                GpuMode::Discrete => ("GpuSwitch_DiscreteTitle", "GpuSwitch_DiscreteMessage"),
                GpuMode::Automatic => ("GpuSwitch_AutomaticTitle", "GpuSwitch_AutomaticMessage"),
                _ => ("GpuSwitch_HybridTitle", "GpuSwitch_HybridMessage"),
            };
            (
                l10n::get(title).into(),
                text(l10n::get(message).into()),
                l10n::get("GpuSwitch_RestartNow").into(),
                Some(l10n::get("GpuSwitch_RestartLater").into()),
                ContentDialogButton::Secondary,
                true,
            )
        }
        DialogKind::Calibration => (
            l10n::get("Calibration_Confirm_Title").into(),
            text(l10n::get("Calibration_Confirm_Message").into()),
            l10n::get("Calibration_Confirm_Start").into(),
            None,
            ContentDialogButton::Primary,
            true,
        ),
        DialogKind::Overclock => (
            l10n::get("GpuClocks_Confirm_Title").into(),
            text(l10n::get("GpuClocks_Confirm_Message").into()),
            l10n::get("GpuClocks_Confirm_Overclock").into(),
            None,
            ContentDialogButton::Close,
            true,
        ),
        DialogKind::BiosPassword { wrong } => {
            let message = l10n::get(if *wrong {
                "BiosPassword_Wrong"
            } else {
                "BiosPassword_Message"
            });
            let password = PasswordBox::new().on_password_changed(
                cx.callback(move |value: std::rc::Rc<str>| Msg::DialogText(id, false, value.to_string())),
            );
            (
                l10n::get("BiosPassword_Title").into(),
                StackPanel::new()
                    .spacing(12.0)
                    .children((text(message.into()), password))
                    .into(),
                l10n::get("BiosPassword_Continue").into(),
                None,
                ContentDialogButton::Primary,
                !dialog.first.is_empty(),
            )
        }
        DialogKind::NewBiosPassword { setting, max_length } => {
            let first = PasswordBox::new()
                .header(TextBlock::new().text(l10n::get("BiosNewPassword_First")))
                .on_password_changed(
                    cx.callback(move |value: std::rc::Rc<str>| Msg::DialogText(id, false, value.to_string())),
                );
            let again = PasswordBox::new()
                .header(TextBlock::new().text(l10n::get("BiosNewPassword_Again")))
                .on_password_changed(
                    cx.callback(move |value: std::rc::Rc<str>| Msg::DialogText(id, true, value.to_string())),
                );
            // Only what the BIOS can take, and the same twice.
            let valid = dialog.first == dialog.second
                && dialog.first.chars().count() <= *max_length
                && opensense_contract::bios::is_plain_text(&dialog.first, false);
            (
                l10n::get("BiosNewPassword_Title").into(),
                StackPanel::new()
                    .spacing(12.0)
                    .children((text(l10n::format("BiosNewPassword_Message", &[setting])), first, again))
                    .into(),
                l10n::get("BiosNewPassword_Set").into(),
                None,
                ContentDialogButton::Primary,
                valid,
            )
        }
        DialogKind::DangerousBiosFirst => (
            l10n::get("BiosDangerousEnable_Title").into(),
            text(l10n::get("BiosDangerousEnable_Message").into()),
            l10n::get("BiosDangerousEnable_Continue").into(),
            None,
            ContentDialogButton::Close,
            true,
        ),
        DialogKind::DangerousBiosSecond => (
            l10n::get("BiosDangerousSure_Title").into(),
            text(l10n::get("BiosDangerousSure_Message").into()),
            l10n::get("BiosDangerousSure_Enable").into(),
            None,
            ContentDialogButton::Close,
            true,
        ),
        DialogKind::BiosPasswordSave { setting } => (
            l10n::get("BiosPasswordSave_Title").into(),
            text(l10n::format("BiosPasswordSave_Message", &[setting])),
            l10n::get("BiosPasswordSave_Save").into(),
            None,
            ContentDialogButton::Close,
            true,
        ),
        DialogKind::BiosDanger { name, value } => (
            l10n::get("BiosDanger_Title").into(),
            text(l10n::format("BiosDanger_Message", &[name, value])),
            l10n::get("BiosDanger_Change").into(),
            None,
            ContentDialogButton::Close,
            true,
        ),
        DialogKind::BiosDefaults { user } => (
            l10n::get(if *user {
                "BiosUserDefaults_Title"
            } else {
                "BiosDefaults_Title"
            })
            .into(),
            text(
                l10n::get(if *user {
                    "BiosUserDefaults_Message"
                } else {
                    "BiosDefaults_Message"
                })
                .into(),
            ),
            l10n::get("BiosDefaults_Load").into(),
            None,
            ContentDialogButton::Close,
            true,
        ),
        DialogKind::BootLogo {
            picture,
            turn_on_animation,
        } => {
            let message = l10n::get(if *turn_on_animation {
                "BootLogo_Confirm_MessageWithAnimation"
            } else {
                "BootLogo_Confirm_Message"
            });
            let preview = Image::new()
                .source_data(EncodedImage::new(picture.clone()))
                .max_height(240.0)
                .horizontal_alignment(HorizontalAlignment::Left);
            (
                l10n::get("BootLogo_Confirm_Title").into(),
                StackPanel::new()
                    .spacing(12.0)
                    .children((preview, text(message.into())))
                    .into(),
                l10n::get("BootLogo_Confirm_Use").into(),
                None,
                ContentDialogButton::Primary,
                true,
            )
        }
    };
    let mut view = ContentDialog::new()
        .is_open(true)
        .title(title)
        .content(content)
        .primary_button_text(primary)
        .close_button_text(l10n::get("GpuSwitch_Cancel"))
        .default_button(default)
        .is_primary_button_enabled(primary_enabled)
        .on_closed(cx.callback(move |result: ContentDialogResult| Msg::DialogClosed(id, result)));
    if let Some(secondary) = secondary {
        view = view.secondary_button_text(secondary);
    }
    view
}
