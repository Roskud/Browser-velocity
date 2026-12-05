//! Velocity Browser on the Servo engine: the browser's own entry point,
//! with Servo installed as the engine of its views before it starts.

// Release builds are GUI programs: no console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod backend;
mod bridge;
mod cookies;
mod download_links;
mod downloads;
mod ext;
mod extension_scheme;
mod filter;
mod geolocation;
mod input;
mod memory;
#[cfg(test)]
mod mute_tests;
mod neterror;
mod pdf;
mod pdf_text;
mod permissions;
mod print;
mod protocols;
mod resources;
mod surface;
mod views;
mod webauthn;

use std::rc::Rc;

use velocity_browser::{
    PRODUCT_NAME, VERSION,
    app::args::{Args, USAGE},
    performance::Metrics,
};

fn main() {
    let metrics = Metrics::new();

    let args = match Args::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(err) => {
            eprintln!("{PRODUCT_NAME} (Servo): {err}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    if args.help {
        println!("{USAGE}");
        return;
    }
    if args.version {
        println!(
            "{PRODUCT_NAME} {VERSION} (Servo {})",
            backend::SERVO_VERSION
        );
        return;
    }

    // The browser's code and Servo's each bring a TLS crypto provider: the
    // default is Servo's (aws-lc-rs, with post-quantum key exchange).
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    velocity_browser::webview::host::set_backend(Rc::new(backend::ServoBackend::new()));
    let code = velocity_browser::app::shell::run(args, metrics);
    std::process::exit(code);
}
