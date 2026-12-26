//! Recover the native window after jvid's fields drop, before eframe drops the swapchain.

use std::ffi::OsString;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::process::{self, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use std::{env, io, thread};

use eframe::{egui_wgpu, wgpu};
use serde::{Deserialize, Serialize};

use super::App;

const REOPEN: &str = "--jvid-reopen";
pub(super) type Log = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

#[derive(Clone, Default, Serialize, Deserialize)]
struct Session {
    #[serde(skip)]
    project: Option<PathBuf>,
    fallback: bool,
    restarted: Option<SystemTime>,
    background: bool,
    minimized: bool,
    #[serde(skip)]
    flush_log: Log,
}

impl Session {
    fn incoming(mut args: impl Iterator<Item = OsString>) -> Self {
        let first = args.next();
        if first.as_deref() == Some(REOPEN.as_ref())
            && let Some(state) = args.next()
            && let Ok(mut session) = serde_json::from_str::<Self>(&state.to_string_lossy())
        {
            session.project = args.next().map(PathBuf::from);
            return session;
        }
        Self {
            project: first.map(PathBuf::from),
            ..Default::default()
        }
    }

    fn command(&self) -> io::Result<Command> {
        // Keep OS paths lossless and recovery arguments private to the new copy.
        let state = serde_json::to_string(self)?;
        let mut child = Command::new(env::current_exe()?);
        child.arg(REOPEN).arg(state).args(&self.project);
        Ok(child)
    }

    fn launch(&self) -> io::Result<()> {
        self.command()?.spawn()?;
        Ok(())
    }

    fn configure(
        &self,
        options: &mut eframe::NativeOptions,
        windows: bool,
        overridden: bool,
    ) -> bool {
        if self.background || self.minimized {
            options.viewport = std::mem::take(&mut options.viewport).with_active(false);
            if windows {
                // winit's SW_MAXIMIZE can activate even a non-active window.
                // Apply this after eframe has restored the stored window settings.
                options.window_builder = Some(Box::new(|window| window.with_maximized(false)));
            }
        }
        if windows
            && !overridden
            && !self.fallback
            && let egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup
        {
            setup.instance_descriptor.backends = wgpu::Backends::DX12;
            return true;
        }
        false
    }

    fn can_restart(&self, now: SystemTime) -> bool {
        self.restarted.is_none_or(|last| {
            now.duration_since(last).unwrap_or_default() >= Duration::from_secs(60)
        })
    }

    fn recover(mut self) -> ! {
        // Hold the lock until exit so a slow destructor and the timeout cannot both relaunch.
        let mut log = self.flush_log.lock().unwrap_or_else(|e| e.into_inner());
        let now = SystemTime::now();
        if !self.can_restart(now) {
            tracing::error!("Second crash within one minute, stopping");
        } else {
            self.restarted = Some(now);
            match self.launch() {
                Ok(()) => tracing::warn!("Reopening jvid after a window panic"),
                Err(error) => tracing::error!("Failed to reopen jvid: {error}"),
            }
        }
        if let Some(flush) = log.take() {
            flush();
        }
        process::exit(1);
    }
}

pub(super) fn run(
    mut options: eframe::NativeOptions,
    flush_log: Log,
    create: impl FnOnce(
        &eframe::CreationContext<'_>,
        Option<PathBuf>,
    ) -> Result<App, Box<dyn std::error::Error + Send + Sync>>,
) -> eframe::Result {
    let mut session = Session::incoming(env::args_os().skip(1));
    session.flush_log = flush_log;
    let dx12 = session.configure(
        &mut options,
        cfg!(windows),
        env::var_os("WGPU_BACKEND").is_some(),
    );
    let startup = session.project.clone();
    let minimized = session.minimized;
    let mut pending = Some(session);
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        eframe::run_native(
            "jvid",
            options,
            Box::new(|cc| {
                let mut app = create(cc, startup)?;
                app.recovery.attach(cc, minimized);
                #[cfg(debug_assertions)]
                test_crash(cc, pending.as_ref().is_some_and(|s| s.restarted.is_some()));
                app.recovery.session = pending.take();
                Ok(Box::new(app))
            }),
        )
    }));
    match (result, pending) {
        (Ok(Err(error @ eframe::Error::Wgpu(_))), Some(mut session)) if dx12 => {
            // winit cannot create a second event loop in this process.
            tracing::warn!("DX12 startup failed: {error}, retrying default graphics");
            session.fallback = true;
            session
                .launch()
                .map_err(|e| eframe::Error::AppCreation(Box::new(e)))
        }
        (Ok(result), _) => result,
        (Err(_), Some(mut session)) => {
            session.fallback |= dx12;
            session.recover()
        }
        (Err(payload), None) => panic::resume_unwind(payload),
    }
}

#[derive(Default)]
pub(super) struct Guard {
    session: Option<Session>,
    window: Option<Box<dyn FnOnce() -> (bool, bool)>>,
}

impl Guard {
    fn attach(&mut self, cc: &eframe::CreationContext<'_>, minimized: bool) {
        if let Some(render) = &cc.wgpu_render_state {
            let info = render.adapter.get_info();
            tracing::info!(
                adapter = ?info.name,
                backend = ?info.backend,
                driver = ?info.driver,
                details = ?info.driver_info,
                "Graphics device"
            );
            render.device.set_device_lost_callback(|reason, message| {
                tracing::error!(?reason, %message, "Graphics device lost");
            });
        }
        if minimized {
            cc.egui_ctx
                .send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        if let Some(window) = cc.winit_window().cloned() {
            // A minimized window may never run another UI pass.
            self.window = Some(Box::new(move || {
                (window.has_focus(), window.is_minimized().unwrap_or(false))
            }));
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if self.closing || !thread::panicking() {
            self.recovery.session = None;
            return;
        }
        let Some(session) = &mut self.recovery.session else {
            return;
        };
        session.project = self.path.take();
        if let Some(window) = self.recovery.window.take() {
            let (focused, minimized) = window();
            session.background = !focused;
            session.minimized = minimized;
        }
        self.queue.cancel_all();
        self.subtitles.close();
        self.autosave.stop();

        // A blocked probe, codec or transcription can hold Pool::drop indefinitely.
        let timeout = session.clone();
        if let Err(error) = thread::Builder::new().spawn(move || {
            thread::sleep(Duration::from_secs(2));
            timeout.recover();
        }) {
            tracing::error!("Cannot bound window cleanup: {error}");
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if thread::panicking()
            && let Some(session) = self.session.take()
        {
            session.recover();
        }
    }
}

#[cfg(debug_assertions)]
fn test_crash(cc: &eframe::CreationContext<'_>, restarted: bool) {
    let Ok(mode) = std::env::var("JVID_TEST_CRASH") else {
        return;
    };
    if restarted && mode != "repeat" {
        return;
    }
    let Some(render) = &cc.wgpu_render_state else {
        return;
    };
    let delay = Duration::from_secs(5);
    if mode == "device" || mode == "upload" {
        let device = render.device.clone();
        let ctx = cc.egui_ctx.clone();
        if mode == "upload" {
            device.set_device_lost_callback(|_, _| {});
        }
        thread::spawn(move || {
            thread::sleep(delay);
            device.destroy();
            if mode == "device" {
                let _ = device.poll(wgpu::PollType::wait_indefinitely());
            }
            ctx.request_repaint();
        });
    } else if mode == "panic" || mode == "repeat" {
        let start = std::time::Instant::now();
        cc.egui_ctx.on_begin_pass(
            "test_crash",
            Arc::new(move |ui| {
                let Some(left) = delay.checked_sub(start.elapsed()) else {
                    panic!("forced window panic");
                };
                ui.ctx().request_repaint_after(left);
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autosave;
    use jvid_core::model::Project;

    #[test]
    fn restart_carries_the_current_path_and_the_minute_limit_through_fallback() {
        let now = SystemTime::now();
        let project = PathBuf::from("試合 highlights.jvid");
        let session = Session {
            project: Some(project.clone()),
            fallback: true,
            background: true,
            minimized: true,
            restarted: Some(now),
            ..Default::default()
        };
        let command = session.command().unwrap();
        let child = Session::incoming(command.get_args().map(OsString::from));
        assert_eq!(child.project, Some(project));
        assert!(child.fallback && child.background && child.minimized);
        let mut options = eframe::NativeOptions::default();
        assert!(!child.configure(&mut options, true, false));
        assert_eq!(options.viewport.active, Some(false));
        assert!(!child.can_restart(now - Duration::from_secs(1)));
        assert!(!child.can_restart(now + Duration::from_secs(59)));
        assert!(child.can_restart(now + Duration::from_secs(60)));
        assert_eq!(command.get_envs().count(), 0);
    }

    #[test]
    fn startup_preserves_normal_arguments_and_retries_only_default_windows_graphics() {
        let session = Session::incoming([OsString::from("clip.mp4")].into_iter());
        assert_eq!(session.project, Some(PathBuf::from("clip.mp4")));
        let mut options = eframe::NativeOptions::default();
        assert!(!session.configure(&mut options, false, false));
        assert!(!session.configure(&mut options, true, true));
        assert!(session.configure(&mut options, true, false));
        let egui_wgpu::WgpuSetup::CreateNew(setup) = options.wgpu_options.wgpu_setup else {
            panic!("expected a new device")
        };
        assert_eq!(setup.instance_descriptor.backends, wgpu::Backends::DX12);
    }

    #[test]
    fn inactive_or_minimized_reopens_without_activation_even_with_saved_maximize() {
        for (background, minimized) in [(true, false), (false, true)] {
            let session = Session {
                background,
                minimized,
                ..Default::default()
            };
            let mut options = eframe::NativeOptions::default();
            session.configure(&mut options, true, false);
            let viewport = options.window_builder.unwrap()(options.viewport.with_maximized(true));
            assert_eq!(viewport.active, Some(false));
            assert_eq!(viewport.maximized, Some(false));
        }
    }

    #[test]
    fn missing_project_still_offers_its_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("moved.jvid");
        autosave::write(&Project::default(), &project).unwrap();
        let mut app = App::restore(None);
        app.open_startup(Some(project.clone()));
        let prompt = app.prompts.remove(0);
        assert!(matches!(prompt, super::super::Prompt::Restore { .. }));
        app.answer(prompt, 0);
        assert_eq!(app.path.as_ref(), Some(&project));
        assert!(app.history.is_dirty());
        assert!(!project.exists());
    }
}
