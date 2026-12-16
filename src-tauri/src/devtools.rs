//! Development-only automation hook.
//!
//! When `OAK_DEV_SOCKET` is set, Oak listens on that unix socket. Each
//! connection sends the body of an async JavaScript function; Oak runs it in
//! the main webview and writes back the JSON-encoded return value. This is how
//! the end-to-end checks drive the real app. Without the variable nothing
//! listens and the command below rejects every call.

use std::collections::HashMap;
use std::sync::Mutex;
use tauri::{AppHandle, Manager, State};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;

#[derive(Default)]
pub struct Pending(Mutex<HashMap<String, oneshot::Sender<String>>>);

#[tauri::command]
pub fn dev_result(pending: State<'_, Pending>, id: String, value: String) {
    if let Some(tx) = pending.0.lock().unwrap().remove(&id) {
        let _ = tx.send(value);
    }
}

pub fn start(app: &AppHandle) {
    let Some(path) = std::env::var_os("OAK_DEV_SOCKET") else { return };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = std::fs::remove_file(&path);
        let Ok(listener) = tokio::net::UnixListener::bind(&path) else {
            eprintln!("oak: cannot bind dev socket");
            return;
        };
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { break };
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let mut code = String::new();
                if stream.read_to_string(&mut code).await.is_err() {
                    return;
                }
                let id = crate::util::new_id();
                let (tx, rx) = oneshot::channel();
                app.state::<Pending>().0.lock().unwrap().insert(id.clone(), tx);
                let script = format!(
                    "(async () => {{ let r; try {{ r = await (async () => {{ {code}\n }})(); \
                     r = JSON.stringify(r === undefined ? null : r); }} catch (e) {{ \
                     r = JSON.stringify({{ __error: String((e && e.stack) || e) }}); }} \
                     window.__TAURI_INTERNALS__.invoke('dev_result', {{ id: '{id}', value: r }}); }})()"
                );
                let reply = match app.get_webview_window("main") {
                    Some(window) if window.eval(&script).is_ok() => {
                        match tokio::time::timeout(std::time::Duration::from_secs(120), rx).await {
                            Ok(Ok(value)) => value,
                            _ => "{\"__error\":\"timeout\"}".to_string(),
                        }
                    }
                    _ => "{\"__error\":\"no window\"}".to_string(),
                };
                let _ = stream.write_all(reply.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
}
