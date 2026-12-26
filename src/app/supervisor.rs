//! Restarting the CEF browser process after a crash. The supervisor never
//! opens a profile or runs Chromium; it waits for its one UI process.

#[cfg(all(shell, windows, target_arch = "x86_64", feature = "cef-engine"))]
mod windows;
#[cfg(all(shell, windows, target_arch = "x86_64", feature = "cef-engine"))]
pub(crate) use windows::ProbeProcess;
#[cfg(all(shell, windows, target_arch = "x86_64", feature = "cef-engine"))]
pub use windows::{
    bootstrap, disarm, identify_profile, mark_ready, needs_ready, restored, supervised,
};

#[cfg(not(all(shell, windows, target_arch = "x86_64", feature = "cef-engine")))]
pub fn restored() -> bool {
    false
}

#[cfg(not(all(shell, windows, target_arch = "x86_64", feature = "cef-engine")))]
pub fn supervised() -> bool {
    false
}

#[cfg(any(
    test,
    all(shell, windows, target_arch = "x86_64", feature = "cef-engine")
))]
mod policy {
    use crate::app::args::Args;
    use std::{
        collections::VecDeque,
        ffi::OsString,
        time::{Duration, Instant},
    };

    pub struct RestartBudget(VecDeque<Instant>);

    impl RestartBudget {
        pub fn new() -> Self {
            Self(VecDeque::new())
        }

        pub fn allow(&mut self, now: Instant) -> bool {
            self.0
                .retain(|at| now.saturating_duration_since(*at) < Duration::from_secs(120));
            if self.0.len() >= 3 {
                return false;
            }
            self.0.push_back(now);
            true
        }
    }

    /// Only known options are forwarded. Startup URLs are not replayed
    /// after a saved session is restored, including for private launches.
    pub fn arguments(args: &Args, restore: bool) -> Vec<OsString> {
        let mut out = Vec::new();
        if let Some(profile) = &args.profile {
            out.extend(["--profile".into(), profile.into()]);
        }
        if let Some(dir) = &args.user_data_dir {
            out.extend(["--user-data-dir".into(), dir.as_os_str().into()]);
        }
        if let Some(level) = &args.log_level {
            out.extend(["--log-level".into(), level.into()]);
        }
        for (on, flag) in [
            (args.private, "--private"),
            (args.new_window, "--new-window"),
            (args.native_frame, "--native-frame"),
            (args.allow_extensions, "--allow-extensions"),
            (args.cef_recovery_probe, "--cef-recovery-probe"),
        ] {
            if on {
                out.push(flag.into());
            }
        }
        if !restore && !args.urls.is_empty() {
            if args.urls.iter().any(|url| url.starts_with("--")) {
                out.push("--".into());
            }
            out.extend(args.urls.iter().map(OsString::from));
        }
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn repeated_crashes_stop_but_an_old_crash_does_not_count_forever() {
            let mut budget = RestartBudget::new();
            let now = Instant::now();
            for _ in 0..3 {
                assert!(budget.allow(now));
            }
            assert!(!budget.allow(now + Duration::from_secs(119)));
            assert!(budget.allow(now + Duration::from_secs(120)));
        }

        #[test]
        fn recovery_preserves_the_profile_but_does_not_replay_private_urls() {
            let args = Args {
                urls: vec!["https://private.example/".into()],
                profile: Some("profile-a".into()),
                user_data_dir: Some("profile root".into()),
                private: true,
                allow_extensions: true,
                restart_of: Some(123),
                ..Default::default()
            };
            let recovered = arguments(&args, true);
            assert!(recovered.contains(&OsString::from("--private")));
            assert!(recovered.contains(&OsString::from("profile-a")));
            assert!(recovered.contains(&OsString::from("profile root")));
            assert!(!recovered.contains(&OsString::from("https://private.example/")));
            assert!(!recovered.contains(&OsString::from("--restart-of")));
            assert!(arguments(&args, false).contains(&OsString::from("https://private.example/")));
        }

        #[test]
        fn arguments_separates_positional_urls_that_start_with_double_dash() {
            let args = Args {
                urls: vec!["--weird-file.html".into()],
                ..Default::default()
            };
            let forwarded = arguments(&args, false);
            assert_eq!(
                forwarded,
                vec![OsString::from("--"), OsString::from("--weird-file.html")]
            );
            let parsed = Args::parse(
                forwarded
                    .into_iter()
                    .map(|item| item.into_string().unwrap()),
            )
            .unwrap();
            assert_eq!(parsed.urls, vec!["--weird-file.html"]);
        }
    }
}
