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

    let args = match Args::parse(std::env::args().skip(1)) {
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
