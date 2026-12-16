mod artifacts;
mod brain;
mod commands;
mod daemon;
#[cfg(feature = "desktop")]
mod desktop;
#[cfg(feature = "desktop")]
mod devtools;
mod forge;
mod git;
mod harness;
mod hub;
mod joining;
mod keeper;
#[cfg(feature = "desktop")]
mod link;
#[cfg(all(target_os = "macos", feature = "desktop"))]
mod mac;
mod mcp;
#[cfg(feature = "desktop")]
mod moving;
mod namer;
mod queue;
mod remote;
mod search;
mod stage;
mod store;
mod summary;
mod touched;
mod util;

#[cfg(feature = "desktop")]
use std::sync::Arc;
#[cfg(feature = "desktop")]
use tauri::Manager;

/// Bring Oak's window to the front, or make a new one if there is none.
/// The interface rebuilds itself from the backend.
#[cfg(feature = "desktop")]
pub fn show_window(app: &tauri::AppHandle) {
    let app = app.clone();
    let _ = app.clone().run_on_main_thread(move || {
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.unminimize();
            let _ = window.show();
            let _ = window.set_focus();
            return;
        }
        let Some(config) = app.config().app.windows.first().cloned() else { return };
        if let Err(e) = tauri::WebviewWindowBuilder::from_config(&app, &config).and_then(|b| b.build()) {
            eprintln!("oak: cannot open a window: {e}");
        }
    });
}

/// `oak mcp ...`: the stdio half of Oak's tool server, started by a harness.
pub fn mcp_shim(args: &[String]) -> i32 {
    mcp::shim(args)
}

/// `oak daemon ...`: Oak's daemon without a window.
pub fn daemon_main(args: &[String]) -> i32 {
    daemon::main(args)
}

/// `oak attach ...`: the stdio end of a connection to the daemon.
pub fn attach_main(args: &[String]) -> i32 {
    daemon::attach(args)
}

#[cfg(feature = "desktop")]
pub fn run() {
    // webkit2gtk's DMABUF renderer crashes on some Wayland compositors
    // ("Error 71 (Protocol error) dispatching to Wayland display").
    #[cfg(target_os = "linux")]
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
    // Before any thread starts, and before harnesses are looked for.
    #[cfg(target_os = "macos")]
    mac::adopt_login_path();

    let mut builder = tauri::Builder::default();
    #[cfg(target_os = "macos")]
    {
        builder = builder.menu(mac::menu).on_menu_event(mac::on_menu);
    }
    // Two instances on one data directory would interleave session logs and
    // start a second harness for the same conversation. A custom data
    // directory is a separate world and may run alongside.
    if std::env::var_os("OAK_DATA_DIR").is_none() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_window(app)));
    } else if mcp::wake(&util::data_dir()) {
        // An Oak on this data directory is already running; it has brought
        // its window to the front.
        return;
    }
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(devtools::Pending::default())
        .setup(|app| {
            // The daemon: this app's own hub, or a connection to it on a host.
            let backend = desktop::Backend::start(app.handle().clone());
            app.manage(backend.clone());
            devtools::start(app.handle());
            // A plain `kill` or Ctrl-C quits as closing the window does: the
            // harnesses carry on, and the next Oak attaches to them again.
            #[cfg(unix)]
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    use tokio::signal::unix::{signal, SignalKind};
                    let (Ok(mut term), Ok(mut int)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt()))
                    else {
                        return;
                    };
                    tokio::select! {
                        _ = term.recv() => {}
                        _ = int.recv() => {}
                    }
                    backend.shutdown();
                    handle.exit(0);
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            desktop::call,
            desktop::call_bytes,
            desktop::open_file,
            desktop::daemon_status,
            desktop::daemon_check,
            desktop::daemon_move,
            desktop::daemon_update,
            desktop::daemon_found,
            desktop::daemon_join_check,
            desktop::daemon_join,
            devtools::dev_result,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Oak");

    app.run(|handle, event| match event {
        // The Dock icon clicked, or Oak opened again, with no window in view.
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen { has_visible_windows: false, .. } => show_window(handle),
        tauri::RunEvent::Exit => {
            if let Some(backend) = handle.try_state::<Arc<desktop::Backend>>() {
                backend.shutdown();
            }
        }
        _ => {}
    });
}
