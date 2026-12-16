#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        // A harness starts `oak mcp ...` to reach the running app's tools. That
        // must not open a window or trip the single-instance check.
        Some("mcp") => std::process::exit(oak_lib::mcp_shim(&args[2..])),
        // Oak's daemon without a window, as it runs on a host.
        Some("daemon") => std::process::exit(oak_lib::daemon_main(&args[2..])),
        // The stdio end of a connection to the daemon, which the app opens over ssh.
        Some("attach") => std::process::exit(oak_lib::attach_main(&args[2..])),
        _ => {}
    }
    #[cfg(feature = "desktop")]
    oak_lib::run();
    #[cfg(not(feature = "desktop"))]
    {
        eprintln!("usage: oak daemon [--data-dir <dir>] | oak attach [--data-dir <dir>]");
        std::process::exit(2);
    }
}
