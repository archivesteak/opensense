//! The OpenSense service: owns the laptop's firmware (as LocalSystem) and serves the app over a named pipe, so the app
//! needs no administrator rights. Registered as OpenSense.Service.exe by the installed app when setup opens it
//! (opensense-app's `setup`).
//!
//! Run outside the service control manager (from a console), it runs the same way until Ctrl+C, without power events.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

use log::LevelFilter;
use opensense_contract::ipc::OpenSenseService;
use opensense_contract::ipc::pipe::PipeServer;
use opensense_contract::settings::paths;
use opensense_core::engine::{OpenSenseEngine, WindowsMachine};
use opensense_core::logging::FileLog;
use windows::Win32::Foundation::TRUE;
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::Services::{SERVICE_ACCEPT_POWEREVENT, SERVICE_CONTROL_POWEREVENT};
use windows::Win32::UI::WindowsAndMessaging::{PBT_APMPOWERSTATUSCHANGE, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND};
use windows::core::BOOL;
use windows_services::{Command, Service};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

/// Starts the engine, serves it on the pipe, and hands the fans back when the service stops (C#'s `EngineHost`).
struct EngineHost {
    engine: Arc<OpenSenseEngine>,
    pipe: Mutex<Option<Arc<PipeServer>>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl EngineHost {
    fn start(&self) {
        // Serve right away: clients connecting at sign-in wait for the snapshot while detection runs. Keep serving when
        // the laptop is unsupported, so the app can say so.
        match PipeServer::new() {
            Ok(pipe) => {
                *lock(&self.pipe) = Some(pipe.clone());
                let engine = self.engine.clone();
                let serving = std::thread::Builder::new()
                    .name("OpenSense pipe server".to_owned())
                    .spawn(move || {
                        let service: Arc<dyn OpenSenseService> = engine.clone();
                        if let Err(error) = pipe.run(service) {
                            pipe_unavailable(&engine, &error);
                        }
                    });
                match serving {
                    Ok(thread) => lock(&self.threads).push(thread),
                    Err(error) => pipe_unavailable(&self.engine, &error),
                }
            }
            Err(error) => pipe_unavailable(&self.engine, &error),
        }

        // Detection talks to WMI and takes a moment; run it off the service's start thread.
        let engine = self.engine.clone();
        let starting = std::thread::Builder::new()
            .name("OpenSense engine start".to_owned())
            .spawn(move || {
                engine.start();
                log::info!("Engine started: {}", engine.state());
            });
        match starting {
            Ok(thread) => lock(&self.threads).push(thread),
            Err(error) => log::error!("Could not start the engine: {error}"),
        }
    }

    fn stop(&self) {
        if let Some(pipe) = lock(&self.pipe).take() {
            pipe.stop();
        }
        for thread in lock(&self.threads).drain(..) {
            let _ = thread.join();
        }
        // Restores firmware fan control if configured, saves settings.
        self.engine.shutdown();
        log::info!("Service stopped");
    }

    /// Services get no window messages: sleep, wake-up and AC changes arrive here and go to the engine.
    fn on_power_event(&self, event: u32) {
        match event {
            PBT_APMSUSPEND => self.engine.notify_suspend(),
            // Sent on every resume (PBT_APMRESUMESUSPEND only follows when the user is present).
            PBT_APMRESUMEAUTOMATIC => self.engine.notify_resume(),
            PBT_APMPOWERSTATUSCHANGE => self.engine.notify_power_source_changed(),
            _ => {}
        }
    }
}

/// Another process owns the pipe name (or the pipe can't be made): nothing can reach the engine, so the service stops,
/// handing the fans back first.
fn pipe_unavailable(engine: &OpenSenseEngine, error: &std::io::Error) {
    log::error!("Cannot serve the OpenSense pipe; another process may own it: {error}");
    engine.shutdown();
    log::logger().flush();
    std::process::exit(1);
}

static CTRL_C: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

extern "system" fn on_console_control(_kind: u32) -> BOOL {
    *lock(&CTRL_C.0) = true;
    CTRL_C.1.notify_all();
    TRUE
}

fn wait_for_ctrl_c() {
    // SAFETY: registers a handler that only touches statics.
    if unsafe { SetConsoleCtrlHandler(Some(on_console_control), true) }.is_err() {
        return;
    }
    let mut pressed = lock(&CTRL_C.0);
    while !*pressed {
        pressed = CTRL_C.1.wait(pressed).unwrap_or_else(|p| p.into_inner());
    }
}

fn main() {
    let secured = opensense_core::settings::secure_machine_directory();
    FileLog::new(paths::machine_directory().join("logs"), "service-", LevelFilter::Warn).install();
    // A service's stderr goes nowhere: a panic (which ends only its thread, or is caught where C# caught every
    // exception) goes into the log, as the CLR put the C# service's unhandled exceptions in the event log.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("{info}");
        log::logger().flush();
        default_hook(info);
    }));
    if let Err(error) = secured {
        log::error!("Cannot secure {}: {error}", paths::machine_directory().display());
        log::logger().flush();
        std::process::exit(1);
    }

    let host = EngineHost {
        engine: OpenSenseEngine::new(Box::new(WindowsMachine::new()), paths::machine()),
        pipe: Mutex::new(None),
        threads: Mutex::new(Vec::new()),
    };
    let result = Service::new()
        .can_stop()
        .can_accept(SERVICE_ACCEPT_POWEREVENT)
        .can_fallback(|_| wait_for_ctrl_c())
        .run(|_, command| match command {
            Command::Start => host.start(),
            Command::Stop => host.stop(),
            Command::Extended(extended) if extended.control == SERVICE_CONTROL_POWEREVENT => {
                host.on_power_event(extended.ty);
            }
            _ => {}
        });
    if let Err(error) = result {
        log::error!("The service could not run: {error}");
        std::process::exit(1);
    }
}
