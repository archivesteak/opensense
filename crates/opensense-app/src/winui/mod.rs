//! The Windows App SDK APIs windows-reactor doesn't wrap, from our own generated bindings: app-wide resources (the
//! implicit styles that lay right-to-left languages out and name the language), the language WinUI's own strings
//! come in, and the XAML menu the notification-area icon shows.

#[allow(
    clippy::all,
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    unused_qualifications,
    unsafe_op_in_unsafe_fn
)]
#[rustfmt::skip]
pub mod bindings;

use std::thread::{self, ThreadId};

use windows_core::{HSTRING, IInspectable, Interface, Ref, Result};

use bindings::{Application, ResourceDictionary, XamlReader};

const XAML_NAMESPACES: &str = r#"xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation" xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml" xmlns:controls="using:Microsoft.UI.Xaml.Controls" xmlns:animatedvisuals="using:Microsoft.UI.Xaml.Controls.AnimatedVisuals""#;

/// Adds the app-wide implicit styles. Runs once the app's resources (XamlControlsResources) are in place.
///
/// windows-reactor sets neither `FlowDirection` nor `Language` on elements, so they come from styles: each window's
/// content is a `RelativePanel` (no WinUI control template uses one), and dialogs, which open outside it, get their
/// own.
pub fn install_app_resources(right_to_left: bool, language: &str) -> Result<()> {
    let direction = if right_to_left { "RightToLeft" } else { "LeftToRight" };
    let xaml = format!(
        r#"<ResourceDictionary {XAML_NAMESPACES}>
  <Style TargetType="RelativePanel">
    <Setter Property="FlowDirection" Value="{direction}" />
    <Setter Property="Language" Value="{language}" />
  </Style>
  <Style TargetType="ContentDialog" BasedOn="{{StaticResource DefaultContentDialogStyle}}">
    <Setter Property="FlowDirection" Value="{direction}" />
    <Setter Property="Language" Value="{language}" />
  </Style>
  <!-- The title (the title bar's content) sits next to the icon, where WinUI's own title text would, and the bar keeps
       the compact height it has with a title only (content would make it 48 px). -->
  <HorizontalAlignment x:Key="TitleBarContentHorizontalAlignment">Left</HorizontalAlignment>
  <x:Double x:Key="TitleBarExpandedHeight">32</x:Double>
  <!-- The Lighting page's colour pickers, all alike: a ring, no "more" button. -->
  <Style TargetType="ColorPicker">
    <Setter Property="ColorSpectrumShape" Value="Ring" />
    <Setter Property="IsMoreButtonVisible" Value="False" />
  </Style>
"#
    );
    // Toggle switches as the C# app's settings cards showed them; the two elsewhere there had no On/Off text and are
    // placed as they were (see `theme::bare_toggle`). Expanders with the settings expander's chevron.
    let xaml = format!(
        "{xaml}{}{}</ResourceDictionary>",
        include_str!("toggle_switch.xaml"),
        include_str!("expander.xaml")
    );
    let dictionary: ResourceDictionary = XamlReader::Load(&HSTRING::from(xaml))?.cast()?;
    Application::Current()?
        .Resources()?
        .MergedDictionaries()?
        .Append(&dictionary)
}

/// The name WinUI gives NavigationView's own Settings item, in the app's language (from WinUI's .pri), for the
/// footer item that stands in for it.
pub fn settings_item_name() -> String {
    thread_local! {
        static NAME: std::cell::OnceCell<String> = const { std::cell::OnceCell::new() };
    }
    NAME.with(|name| {
        name.get_or_init(|| match winui_string("SettingsButtonName") {
            Ok(text) if !text.is_empty() => text,
            Ok(_) => "Settings".into(),
            Err(error) => {
                log::warn!("WinUI's Settings string could not be read: {error}");
                "Settings".into()
            }
        })
        .clone()
    })
}

/// A string from WinUI's own resources ("Microsoft.UI.Xaml/Resources" in the app's resources.pri, where the build merges
/// them, else in WinUI's own .pri), as WinUI reads it. The default context follows the primary language override set at
/// startup.
fn winui_string(key: &str) -> Result<String> {
    use bindings::ResourceManager;
    let read = |manager: ResourceManager| -> Result<String> {
        let map = manager
            .MainResourceMap()?
            .GetSubtree(&HSTRING::from("Microsoft.UI.Xaml/Resources"))?;
        Ok(map.GetValue(&HSTRING::from(key))?.ValueAsString()?.to_string_lossy())
    };
    ResourceManager::new().and_then(read).or_else(|_| {
        let pri = crate::app_directory().join("Microsoft.UI.Xaml.Controls.pri");
        ResourceManager::CreateInstance(&HSTRING::from(pri.as_os_str())).and_then(read)
    })
}

/// Loads a XAML fragment (a style, a template) written with the default namespaces.
pub fn load_xaml<T: Interface>(xaml: &str) -> Result<T> {
    XamlReader::Load(&HSTRING::from(xaml))?.cast()
}

/// Sets the language WinUI's own strings come in (the colour picker, the On/Off of a toggle switch, dialogs' buttons).
/// Must run before WinUI loads any of them.
pub fn set_primary_language_override(language: &str) -> Result<()> {
    bindings::ApplicationLanguages::SetPrimaryLanguageOverride(&HSTRING::from(language))
}

/// A value that may only be touched on the thread that made it: lets a UI-thread closure (holding `Rc`s) serve as a
/// WinRT event handler, which windows-rs requires to be `Send + Sync`. XAML raises its events on the UI thread.
pub struct UiThread<T> {
    value: std::mem::ManuallyDrop<T>,
    thread: ThreadId,
}

// SAFETY: the value is only reached through `get`, which checks the thread, and dropped on its own thread (leaked
// elsewhere).
unsafe impl<T> Send for UiThread<T> {}
// SAFETY: as above.
unsafe impl<T> Sync for UiThread<T> {}

impl<T> UiThread<T> {
    pub fn new(value: T) -> Self {
        Self {
            value: std::mem::ManuallyDrop::new(value),
            thread: thread::current().id(),
        }
    }

    pub fn get(&self) -> &T {
        assert_eq!(
            thread::current().id(),
            self.thread,
            "a UI-thread value used on another thread"
        );
        &self.value
    }
}

impl<T> Drop for UiThread<T> {
    fn drop(&mut self) {
        // A WinRT object can drop its last reference to a handler on any thread; the value then leaks rather than
        // dropping its `Rc`s on the wrong thread.
        if thread::current().id() == self.thread {
            // SAFETY: dropped once, here.
            unsafe { std::mem::ManuallyDrop::drop(&mut self.value) };
        }
    }
}

/// A routed event handler (Loaded, Click) for a UI-thread closure; its arguments are unused.
pub fn routed_handler(
    f: impl Fn() + 'static,
) -> impl Fn(Ref<'_, IInspectable>, Ref<'_, bindings::RoutedEventArgs>) + Send + Sync + 'static {
    let f = UiThread::new(f);
    move |_, _| (f.get())()
}
