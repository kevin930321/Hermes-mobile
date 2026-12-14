//! Renders the interface's screens to PNG files, one per scene, for review in CI.

use crate::{install_ui, show_scene, wire, AppWindow};
use slint::ComponentHandle;
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

/// The scenes, in the order they are rendered.
pub const SCENES: [&str; 33] = [
    "conversation",
    "work",
    "running",
    "drawer",
    "new",
    "approval",
    "models",
    "actions",
    "settings",
    "signin",
    "address",
    "light",
    "zh",
    "media",
    "attach",
    "menu",
    "edit",
    "effort",
    "tasks",
    "files",
    "preview",
    "skills",
    "memory",
    "config",
    "files-panel",
    "editor",
    "more",
    "view",
    "light-new",
    "light-work",
    "light-drawer",
    "light-models",
    "light-effort",
];

fn save(window: &AppWindow, path: &PathBuf) -> Result<(), String> {
    let buffer = window.window().take_snapshot().map_err(|e| e.to_string())?;
    image::save_buffer(path, buffer.as_bytes(), buffer.width(), buffer.height(), image::ColorType::Rgba8).map_err(|e| e.to_string())
}

/// Show each scene in turn, let it settle (sheets animate for 240ms), and save a snapshot.
pub fn capture(dir: &str) -> Result<(), slint::PlatformError> {
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).map_err(|e| slint::PlatformError::Other(format!("cannot create {}: {e}", dir.display())))?;
    let window = AppWindow::new()?;
    install_ui(&window, None);
    wire(&window, None);
    // A typical phone, in logical pixels.
    window.window().set_size(slint::LogicalSize::new(412.0, 892.0));
    window.show()?;

    let next = Rc::new(Cell::new(0usize));
    let failed = Rc::new(Cell::new(false));
    let timer = slint::Timer::default();
    {
        let window = window.clone_strong();
        let failed = failed.clone();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(700), move || {
            let index = next.get();
            if index > 0 {
                let scene = SCENES[index - 1];
                let path = dir.join(format!("{index:02}-{scene}.png"));
                match save(&window, &path) {
                    Ok(()) => println!("saved {}", path.display()),
                    Err(error) => {
                        eprintln!("could not save {}: {error}", path.display());
                        failed.set(true);
                    }
                }
            }
            if index == SCENES.len() {
                let _ = slint::quit_event_loop();
                return;
            }
            show_scene(&window, SCENES[index]);
            next.set(index + 1);
        });
    }
    slint::run_event_loop()?;
    if failed.get() {
        return Err(slint::PlatformError::Other("some screenshots could not be saved".into()));
    }
    Ok(())
}
