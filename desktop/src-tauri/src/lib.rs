use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};

use memtrace_personal::serve_runner::{default_data_dir, start_local_server, RunningLocalServer, ServeOptions};
use tauri::{AppHandle, Manager, RunEvent, Url, WebviewUrl, WebviewWindowBuilder};

pub struct DesktopRuntimeState {
    server: tokio::sync::Mutex<Option<RunningLocalServer>>,
    port: AtomicU16,
    exiting: AtomicBool,
    data_dir_lock: Mutex<Option<File>>,
}

/// Decides whether the desktop window may navigate to `url_str`.
/// Only `about:blank` and exact `http://127.0.0.1:<expected_port>` origins are permitted.
/// External hosts, other ports, localhost aliases, file:// and javascript: URLs are all rejected.
pub fn is_navigation_allowed(url_str: &str, expected_port: u16) -> bool {
    let Ok(u) = Url::parse(url_str) else {
        return false;
    };
    if u.scheme() == "about" {
        return u.path() == "blank";
    }
    u.scheme() == "http"
        && u.host_str() == Some("127.0.0.1")
        && u.port() == Some(expected_port)
}

/// Acquires an OS advisory exclusive lock on `<data_dir>/desktop.lock` using std `File::try_lock`
/// (flock on Unix, LockFileEx on Windows). The lock is owned by the open file handle and released
/// automatically by the OS on process exit. Returns `Ok(None)` if another live process holds it.
pub fn acquire_desktop_data_dir_lock(data_dir: &Path) -> io::Result<Option<File>> {
    std::fs::create_dir_all(data_dir)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(data_dir.join("desktop.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

fn arg_value(flag: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn resolve_data_dir() -> PathBuf {
    if let Some(d) = arg_value("--data-dir").filter(|s| !s.trim().is_empty()) {
        return PathBuf::from(d);
    }
    default_data_dir()
}

fn trigger_graceful_exit(app: &AppHandle, state: &Arc<DesktopRuntimeState>) {
    if state.exiting.swap(true, Ordering::SeqCst) {
        return;
    }
    let app_handle = app.clone();
    let st = state.clone();
    tauri::async_runtime::spawn(async move {
        let srv_opt = { st.server.lock().await.take() };
        if let Some(srv) = srv_opt {
            if let Err(e) = srv.shutdown().await {
                eprintln!("MemTrace Personal shutdown warning: {e}");
            }
        }
        // Release the data-dir lock explicitly before exiting the event loop.
        if let Ok(mut g) = st.data_dir_lock.lock() {
            g.take();
        }
        app_handle.exit(0);
    });
}

fn create_main_window(app: &AppHandle, state: &Arc<DesktopRuntimeState>, ui_url: &str, port: u16, data_dir: &Path) -> tauri::Result<()> {
    let ui_url_owned = ui_url.to_string();
    let state_for_close = state.clone();
    let app_for_close = app.clone();

    let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(ui_url.parse().expect("server ui_url must be valid")))
        .title("MemTrace Personal · 个人记忆")
        .inner_size(1280.0, 840.0)
        .min_inner_size(960.0, 640.0)
        .resizable(true)
        .on_navigation(move |url| is_navigation_allowed(url.as_str(), port))
        .build()?;

    window.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            // Intercept immediate close: drain HTTP, stop worker, checkpoint WAL and release locks first.
            api.prevent_close();
            trigger_graceful_exit(&app_for_close, &state_for_close);
        }
    });

    // Smoke-test / diagnostics hook: record which URL and window state were created.
    if let Ok(json_str) = serde_json::to_string(&serde_json::json!({
        "window_label": window.label(),
        "loaded_url": ui_url_owned,
        "port": port,
    })) {
        let _ = std::fs::write(data_dir.join("desktop-window.json"), json_str);
    }
    Ok(())
}

pub fn run() {
    let data_dir = resolve_data_dir();
    let pair_ticket = arg_value("--pair-ticket").or_else(|| std::env::var("MEMTRACE_DESKTOP_TICKET").ok()).filter(|s| !s.trim().is_empty());

    let mut builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }));

    builder = builder.setup(move |app| {
        let data_dir_for_start = data_dir.clone();
        let lock_guard = match acquire_desktop_data_dir_lock(&data_dir) {
            Ok(Some(f)) => Some(f),
            Ok(None) => {
                eprintln!("MemTrace Personal desktop is already running for data directory {}", data_dir.display());
                return Err(Box::new(io::Error::new(io::ErrorKind::AlreadyExists, "desktop instance already running for this data directory")));
            }
            Err(e) => {
                eprintln!("Failed to acquire desktop data-dir lock at {}: {e}", data_dir.display());
                return Err(Box::new(e));
            }
        };

        let state = Arc::new(DesktopRuntimeState {
            server: tokio::sync::Mutex::new(None),
            port: AtomicU16::new(0),
            exiting: AtomicBool::new(false),
            data_dir_lock: Mutex::new(lock_guard),
        });
        app.manage(state.clone());

        let app_handle = app.handle().clone();
        let state_for_task = state.clone();
        tauri::async_runtime::spawn(async move {
            let opts = ServeOptions {
                listen: "127.0.0.1:0".parse().expect("static loopback socketaddr"),
                no_worker: false,
                open_browser: false,
                log_stderr: true,
                pair_ticket,
            };
            match start_local_server(&data_dir_for_start, false, opts).await {
                Ok(srv) => {
                    let port = srv.port();
                    let ui_url = srv.ui_url().to_string();
                    state_for_task.port.store(port, Ordering::SeqCst);
                    {
                        let mut slot = state_for_task.server.lock().await;
                        *slot = Some(srv);
                    }
                    let st_main = state_for_task.clone();
                    let app_main = app_handle.clone();
                    let ui_for_main = ui_url.clone();
                    let dir_for_main = data_dir_for_start.clone();
                    let dispatch_res = app_handle.run_on_main_thread(move || {
                        if let Err(e) = create_main_window(&app_main, &st_main, &ui_for_main, port, &dir_for_main) {
                            eprintln!("Failed to create desktop main window: {e}");
                            app_main.exit(1);
                        }
                    });
                    if let Err(e) = dispatch_res {
                        eprintln!("Failed to dispatch main-thread window creation: {e}");
                        app_handle.exit(1);
                    }
                }
                Err(e) => {
                    eprintln!("Failed to start embedded MemTrace Personal server: {e}");
                    app_handle.exit(1);
                }
            }
        });

        Ok(())
    });

    builder
        .build(tauri::generate_context!())
        .expect("error while building MemTrace Personal desktop application")
        .run(move |app_handle, event| {
            if let RunEvent::ExitRequested { api, .. } = event {
                let state = app_handle.state::<Arc<DesktopRuntimeState>>();
                if !state.exiting.load(Ordering::SeqCst) {
                    api.prevent_exit();
                    trigger_graceful_exit(app_handle, &state);
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_whitelist_only_allows_exact_loopback_port() {
        let port = 18765;
        assert!(is_navigation_allowed(&format!("http://127.0.0.1:{port}/#t=abc"), port));
        assert!(is_navigation_allowed(&format!("http://127.0.0.1:{port}/search"), port));
        assert!(is_navigation_allowed("about:blank", port));

        assert!(!is_navigation_allowed(&format!("http://127.0.0.1:{}/", port + 1), port));
        assert!(!is_navigation_allowed(&format!("http://localhost:{port}/"), port));
        assert!(!is_navigation_allowed(&format!("https://127.0.0.1:{port}/"), port));
        assert!(!is_navigation_allowed("https://evil.example/phish", port));
        assert!(!is_navigation_allowed("file:///etc/passwd", port));
        assert!(!is_navigation_allowed("javascript:alert(1)", port));
        assert!(!is_navigation_allowed("not a url", port));
    }

    #[test]
    fn desktop_data_dir_lock_excludes_second_holder_and_releases_on_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let f1 = acquire_desktop_data_dir_lock(tmp.path()).unwrap().expect("first lock acquired");
        let second = acquire_desktop_data_dir_lock(tmp.path()).unwrap();
        assert!(second.is_none(), "second concurrent lock attempt must fail while first handle alive");
        drop(f1);
        let f3 = acquire_desktop_data_dir_lock(tmp.path()).unwrap().expect("lock re-acquired after first dropped");
        drop(f3);
    }
}
