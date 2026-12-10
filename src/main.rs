//! Velocity Browser entry point.

// Release builds are GUI programs: no console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use velocity_browser::{
    app::args::{Args, USAGE},
    performance::Metrics,
    PRODUCT_NAME, VERSION,
};

fn main() {
    // Start the clock first: every start-up milestone is measured from here.
    let metrics = Metrics::new();

    // CEF's sub-processes are this executable too, with CEF's arguments.
    #[cfg(all(windows, feature = "cef-engine"))]
    {
        if let Some(code) = velocity_browser::webview::cef::run_subprocess() {
            std::process::exit(code);
        }
        // Before anything is taken (the profile above all): the browser goes
        // on in a copy of itself without an administrator's rights.
        if velocity_browser::webview::cef::relaunch_without_rights() {
            std::process::exit(0);
        }
        // Anywhere on the line: Chromium, starting itself again without an
        // administrator's rights, puts its own switches among ours.
        let raw: Vec<String> = std::env::args().skip(1).collect();
        if raw.iter().any(|arg| arg == "--cef-check") {
            let report = raw
                .iter()
                .find(|arg| !arg.starts_with("--"))
                .cloned()
                .unwrap_or_else(|| "cef-check.json".into());
            std::process::exit(velocity_browser::webview::cef::check::run(
                std::path::Path::new(&report),
            ));
        }
    }

    // Chromium, starting the browser again without an administrator's
    // rights, adds a switch of its own: not the browser's to read.
    let raw = std::env::args()
        .skip(1)
        .filter(|arg| !(cfg!(feature = "cef-engine") && arg == "--do-not-de-elevate"));
    let args = match Args::parse(raw) {
        Ok(args) => args,
        Err(err) => {
            eprintln!("{PRODUCT_NAME}: {err}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    if args.help {
        println!("{USAGE}");
        return;
    }
    if args.version {
        println!("{PRODUCT_NAME} {VERSION}");
        return;
    }

    // Relaunched to update: the staged files are put in place before any
    // part of the browser runs, and the browser is started anew.
    #[cfg(shell)]
    if args.apply_update {
        std::process::exit(velocity_browser::update::commands::apply_and_relaunch(
            &args,
        ));
    }

    #[cfg(all(windows, target_arch = "x86_64", feature = "cef-engine"))]
    if let Some(code) = velocity_browser::app::supervisor::bootstrap(&args) {
        std::process::exit(code);
    }

    #[cfg(shell)]
    {
        let code = velocity_browser::app::shell::run(args, metrics);
        std::process::exit(code);
    }

    #[cfg(not(shell))]
    {
        let _ = (args, metrics);
        eprintln!(
            "{PRODUCT_NAME} {VERSION} is a Windows application.\n\
             On this platform only the core library and its tests are built by default;\n\
             the development shell is available with `--features linux-dev-shell`."
        );
        std::process::exit(1);
    }
}
