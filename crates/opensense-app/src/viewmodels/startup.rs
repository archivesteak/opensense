//! What the laptop shows at power-on: the firmware's boot animation and sound, and a custom boot logo.

use std::path::PathBuf;
use std::sync::Arc;

use opensense_contract::boot::{BootLogoImage, BootLogoProblem, BootLogoResult, BootLogoState, PixelSize, rules};

use crate::app::{Model, post};
use crate::dialogs::DialogKind;
use crate::localization as l10n;
use crate::notices::Severity;
use crate::session::Session;

#[derive(Default)]
pub struct StartupViewModel {
    pub boot_animation_available: bool,
    pub boot_animation: bool,
    pub boot_logo_available: bool,
    /// A picture replaces Acer's logo.
    pub custom_logo: bool,
    /// The custom logo's file, for its thumbnail (none when it is too large to read).
    pub logo: Option<Arc<[u8]>>,
    pub boot_logo_description: String,
    /// A picture is being written or removed.
    pub busy: bool,
    screen: Option<PixelSize>,
    logo_request: u64,
}

impl StartupViewModel {
    pub fn available(&self) -> bool {
        self.boot_animation_available || self.boot_logo_available
    }

    fn attach(&mut self, session: &Session) {
        let caps = session.capabilities();
        self.boot_animation_available = caps.boot_animation;
        self.boot_animation = session.firmware().and_then(|f| f.boot_animation).unwrap_or(false);
        self.boot_logo_available = caps.custom_boot_logo;
    }

    fn show_logo(&mut self, request: u64, state: BootLogoState, bios_defaults_remove_it: bool) {
        if request != self.logo_request {
            return;
        }
        self.screen = state.screen;
        self.custom_logo = state.custom;
        // A picture Windows can't decode still counts as custom, without a thumbnail.
        self.logo = state.image.map(Arc::from);
        let description = match state.screen {
            Some(screen) => {
                let max = rules::max_size(screen);
                l10n::format("BootLogo_Description", &[&max.width, &max.height])
            }
            None => l10n::get("BootLogo_DescriptionAnySize").to_owned(),
        };
        // Firmware with the setup's own switch for the picture deletes it when the setup's defaults are loaded.
        self.boot_logo_description = if bios_defaults_remove_it {
            format!("{description}\n{}", l10n::get("BootLogo_BiosDefaults"))
        } else {
            description
        };
    }

    fn message(&self, result: BootLogoResult, image: Option<&BootLogoImage>) -> String {
        match result {
            BootLogoResult::NotGifOrJpeg => l10n::get("BootLogo_NotGifOrJpeg").into(),
            BootLogoResult::FileTooLarge => l10n::get("BootLogo_FileTooLarge").into(),
            BootLogoResult::TooManyPixels if image.is_some() && self.screen.is_some() => {
                let (image, max) = (image.unwrap(), rules::max_size(self.screen.unwrap()));
                l10n::format(
                    "BootLogo_TooManyPixels",
                    &[&image.width, &image.height, &max.width, &max.height],
                )
            }
            BootLogoResult::ColorDepth => l10n::get("BootLogo_ColorDepth").into(),
            BootLogoResult::NotBaseline => l10n::get("BootLogo_NotBaseline").into(),
            BootLogoResult::ScreenUnknown | BootLogoResult::TooManyPixels => l10n::get("BootLogo_ScreenUnknown").into(),
            BootLogoResult::NoSpace => l10n::get("BootLogo_NoSpace").into(),
            _ => l10n::get("BootLogo_WriteFailed").into(),
        }
    }
}

fn problem_result(problem: BootLogoProblem) -> BootLogoResult {
    match problem {
        BootLogoProblem::FileTooLarge => BootLogoResult::FileTooLarge,
        BootLogoProblem::TooManyPixels => BootLogoResult::TooManyPixels,
        BootLogoProblem::ColorDepth => BootLogoResult::ColorDepth,
        BootLogoProblem::NotBaseline => BootLogoResult::NotBaseline,
        _ => BootLogoResult::NotGifOrJpeg,
    }
}

impl Model {
    pub(crate) fn attach_startup(&mut self) {
        self.startup.attach(&self.session);
        if self.startup.boot_logo_available {
            self.load_logo(|_| {});
        }
    }

    /// Reads the logo in use (and the screen it must fit), then runs `then`.
    fn load_logo(&mut self, then: impl FnOnce(&mut Model) + Send + 'static) {
        self.startup.logo_request += 1;
        let request = self.startup.logo_request;
        let bios_defaults = self.session.capabilities().custom_boot_logo_switch;
        self.session.get_boot_logo(move |state| {
            post(move |model| {
                model.startup.show_logo(request, state, bios_defaults);
                then(model);
            })
        });
    }

    fn warn_startup(&mut self, message: impl Into<String>) {
        self.show_notice(l10n::get("Notice_Startup_Title"), message, Severity::Warning, false);
    }

    pub(crate) fn set_boot_animation(&mut self, on: bool) {
        if on == self.startup.boot_animation {
            return;
        }
        self.startup.boot_animation = on;
        self.session.set_boot_animation(on, move |done| {
            post(move |model| {
                if done {
                    model.session.boot_animation_switched(on);
                    return;
                }
                model.startup.boot_animation = !on;
                model.warn_startup(l10n::get("Notice_BootAnimationRejected"));
            })
        });
    }

    pub(crate) fn choose_logo(&mut self) {
        let owner = self.hwnd;
        crate::pictures::pick_picture(owner, |path| post(move |model| model.picture_picked(path)));
    }

    fn picture_picked(&mut self, path: Option<PathBuf>) {
        let Some(path) = path else { return };
        // The screen the picture must fit, as it is now.
        self.load_logo(move |model| {
            if model.startup.screen.is_none() {
                let message = model.startup.message(BootLogoResult::ScreenUnknown, None);
                model.warn_startup(message);
                return;
            }
            let screen = model.startup.screen;
            std::thread::spawn(move || {
                let checked = read_picture(&path, screen);
                post(move |model| model.picture_checked(checked));
            });
        });
    }

    fn picture_checked(&mut self, checked: Result<Vec<u8>, String>) {
        let bytes = match checked {
            Ok(bytes) => bytes,
            Err(message) => {
                self.warn_startup(message);
                return;
            }
        };
        let bytes: Arc<[u8]> = Arc::from(bytes);
        // The firmware shows the logo as part of its boot animation.
        let turn_on_animation = self.startup.boot_animation_available && !self.startup.boot_animation;
        self.dialogs.ask(
            DialogKind::BootLogo {
                picture: Arc::clone(&bytes),
                turn_on_animation,
            },
            move |model, answer| {
                if !answer.confirmed() {
                    return;
                }
                model.startup.busy = true;
                let screen = model.startup.screen;
                model.session.set_boot_logo(Arc::clone(&bytes), move |result| {
                    post(move |model| {
                        if result != BootLogoResult::Done {
                            model.startup.busy = false;
                            let (_, image) = rules::check(&bytes, screen);
                            let message = model.startup.message(result, image.as_ref());
                            model.warn_startup(message);
                            return;
                        }
                        if turn_on_animation {
                            model.set_boot_animation(true);
                        }
                        model.load_logo(|model| model.startup.busy = false);
                    })
                });
            },
        );
    }

    pub(crate) fn restore_logo(&mut self) {
        self.startup.busy = true;
        self.session.restore_boot_logo(|done| {
            post(move |model| {
                if !done {
                    model.warn_startup(l10n::get("BootLogo_RestoreFailed"));
                }
                model.load_logo(|model| model.startup.busy = false);
            })
        });
    }
}

/// The picture's bytes, ready for the firmware; else the message to show.
fn read_picture(path: &std::path::Path, screen: Option<PixelSize>) -> Result<Vec<u8>, String> {
    let message = |result: BootLogoResult, image: Option<&BootLogoImage>| {
        let vm = StartupViewModel {
            screen,
            ..StartupViewModel::default()
        };
        vm.message(result, image)
    };
    // Acer's size limit, checked before reading the whole file.
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() > rules::MAX_BYTES as u64 => return Err(message(BootLogoResult::FileTooLarge, None)),
        Ok(_) => {}
        Err(error) => return Err(l10n::format("BootLogo_ReadFailed", &[&error])),
    }
    let mut bytes = std::fs::read(path).map_err(|error| l10n::format("BootLogo_ReadFailed", &[&error]))?;
    let (mut problem, mut image) = rules::check(&bytes, screen);
    // The firmware decodes only baseline JPEGs: a progressive one (or one sampled oddly) is saved again as one.
    if problem == BootLogoProblem::NotBaseline
        && let Some(baseline) = crate::pictures::to_baseline_jpeg(&bytes)
    {
        bytes = baseline;
        (problem, image) = rules::check(&bytes, screen);
    }
    if problem != BootLogoProblem::None {
        return Err(message(problem_result(problem), image.as_ref()));
    }
    Ok(bytes)
}
