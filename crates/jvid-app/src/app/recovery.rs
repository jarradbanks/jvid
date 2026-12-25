//! Prefer DX12 on Windows, with a one-time retry on the default backends.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;
use std::{env, io};

use eframe::{egui_wgpu, wgpu};
use serde::{Deserialize, Serialize};

use super::App;

const REOPEN: &str = "--jvid-reopen";

#[derive(Clone, Default, Serialize, Deserialize)]
struct Session {
    #[serde(skip)]
    project: Option<PathBuf>,
    fallback: bool,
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
}

pub(super) fn run(
    mut options: eframe::NativeOptions,
    create: impl FnOnce(
        &eframe::CreationContext<'_>,
        Option<PathBuf>,
    ) -> Result<App, Box<dyn std::error::Error + Send + Sync>>,
) -> eframe::Result {
    let session = Session::incoming(env::args_os().skip(1));
    let dx12 = session.configure(
        &mut options,
        cfg!(windows),
        env::var_os("WGPU_BACKEND").is_some(),
    );
    let startup = session.project.clone();
    let mut pending = Some(session);
    let result = eframe::run_native(
        "jvid",
        options,
        Box::new(|cc| {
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
            let app = create(cc, startup)?;
            pending = None;
            Ok(Box::new(app))
        }),
    );
    match (result, pending) {
        (Err(error @ eframe::Error::Wgpu(_)), Some(mut session)) if dx12 => {
            // winit cannot create a second event loop in this process.
            tracing::warn!("DX12 startup failed: {error}, retrying default graphics");
            session.fallback = true;
            session
                .launch()
                .map_err(|e| eframe::Error::AppCreation(Box::new(e)))
        }
        (result, _) => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
