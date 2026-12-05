//! What can be checked of the system's WebAuthn without a user: that the
//! API is there and answers, and what it says to a ceremony nobody is at
//! the machine to complete (printed, not judged: a CI machine has no
//! authenticator and no one to touch one).

use velocity_browser::security::webauthn::registration;

fn main() {
    let version = velocity_webauthn::api_version();
    let available = velocity_webauthn::platform_authenticator_available();
    println!("WebAuthn API version: {version:?}; Windows Hello available: {available}");
    let passed = if cfg!(windows) {
        version.is_some()
    } else {
        version.is_none()
    };
    println!(
        "{} the_system_api_is_there: {}",
        if passed { "pass" } else { "FAIL" },
        if cfg!(windows) {
            "webauthn.dll answers"
        } else {
            "no system API here, as expected"
        }
    );
    if cfg!(windows) {
        let options = serde_json_value();
        let origin = url_of("https://velocity-check.example/");
        match registration(&options, &origin, &|name| name == "example") {
            Ok(request) => {
                // The browser keeps to the timeout itself (15 s here): the
                // ceremony is to end by then, answered or cancelled.
                let started = std::time::Instant::now();
                let (sender, receiver) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let _ = sender.send(velocity_webauthn::make_credential(
                        &request,
                        Default::default(),
                    ));
                });
                match receiver.recv_timeout(std::time::Duration::from_secs(60)) {
                    Ok(answer) => println!(
                        "a ceremony with nobody there ended after {} s: {answer:?}",
                        started.elapsed().as_secs()
                    ),
                    Err(_) => println!(
                        "a ceremony with nobody there did not end in 60 s, though cancelled at its timeout"
                    ),
                }
            }
            Err(refusal) => println!("the request itself was refused: {refusal:?}"),
        }
    }
    std::process::exit(if passed { 0 } else { 1 });
}

fn url_of(text: &str) -> url::Url {
    url::Url::parse(text).expect("an address")
}

fn serde_json_value() -> serde_json::Value {
    serde_json::json!({
        "rp": { "name": "Velocity check" },
        "user": { "id": "AQID", "name": "check", "displayName": "Check" },
        "challenge": "AAAAAAAAAAAAAAAAAAAAAA",
        "pubKeyCredParams": [{ "type": "public-key", "alg": -7 }],
        "timeout": 15000
    })
}
