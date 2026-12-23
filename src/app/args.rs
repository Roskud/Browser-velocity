//! Command-line arguments.

use std::path::PathBuf;

pub const USAGE: &str = "\
Velocity Browser

USAGE:
    velocity [OPTIONS] [URL]...

OPTIONS:
    --profile <ID>          Start with the given profile (default: last used)
    --user-data-dir <DIR>   Keep all browser data in DIR
    --private               Open a private window
    --new-window            Open the URLs in a new window
    --native-frame          Use the standard Windows title bar
    --log-level <LEVEL>     error | warn | info | debug | trace
    --diagnose              Print environment diagnostics and exit
    --self-test <FILE>      Run the built-in end-to-end checks, write a JSON
                            report to FILE and exit (non-zero on failure)
    --allow-extensions      Start the web engine with extensions allowed even
                            if none is installed yet
    --version               Print the version and exit
    --help                  Print this help and exit
";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Args {
    pub urls: Vec<String>,
    pub profile: Option<String>,
    pub user_data_dir: Option<PathBuf>,
    pub private: bool,
    pub new_window: bool,
    pub native_frame: bool,
    pub log_level: Option<String>,
    pub diagnose: bool,
    pub self_test: Option<PathBuf>,
    /// Start the web engine with extensions allowed although none is
    /// installed (so that one can be installed without a restart).
    pub allow_extensions: bool,
    pub version: bool,
    pub help: bool,
    /// Set by the browser when it relaunches itself: wait for this process id
    /// to exit before starting, then restore the previous session.
    pub restart_of: Option<u32>,
    /// Set by the browser when it relaunches itself to update: put the
    /// staged update of its own folder in place, then start the browser.
    pub apply_update: bool,
    /// Internal browser fixture used to verify CEF process recovery.
    pub cef_recovery_probe: bool,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ArgsError {
    #[error("option '{0}' needs a value")]
    MissingValue(String),
    #[error("unknown option '{0}'")]
    UnknownOption(String),
    #[error("invalid value for '{0}'")]
    InvalidValue(String),
}

impl Args {
    /// Parses arguments (without the program name).
    pub fn parse<I, S>(args: I) -> Result<Args, ArgsError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut out = Args::default();
        let mut iter = args.into_iter().map(Into::into);
        let mut positional_only = false;
        while let Some(arg) = iter.next() {
            if positional_only || !arg.starts_with("--") {
                // A bare "-x" is not an option we know; treat single-dash
                // words as positional so odd file names still open.
                out.urls.push(arg);
                continue;
            }
            // Support both "--key value" and "--key=value".
            let (key, inline) = match arg.split_once('=') {
                Some((key, value)) => (key.to_string(), Some(value.to_string())),
                None => (arg.clone(), None),
            };
            let value = |iter: &mut dyn Iterator<Item = String>| {
                inline
                    .clone()
                    .or_else(|| iter.next())
                    .ok_or_else(|| ArgsError::MissingValue(key.clone()))
            };
            match key.as_str() {
                "--" => positional_only = true,
                "--profile" => out.profile = Some(value(&mut iter)?),
                "--user-data-dir" => out.user_data_dir = Some(PathBuf::from(value(&mut iter)?)),
                "--log-level" => out.log_level = Some(value(&mut iter)?),
                "--self-test" => out.self_test = Some(PathBuf::from(value(&mut iter)?)),
                "--cef-recovery-probe"
                    if cfg!(all(windows, target_arch = "x86_64", feature = "cef-engine")) =>
                {
                    out.cef_recovery_probe = true
                }
                "--restart-of" => {
                    out.restart_of = Some(
                        value(&mut iter)?
                            .parse::<u32>()
                            .ok()
                            .filter(|&pid| pid != 0)
                            .ok_or_else(|| ArgsError::InvalidValue(key.clone()))?,
                    )
                }
                "--apply-update" => out.apply_update = true,
                "--private" => out.private = true,
                "--new-window" => out.new_window = true,
                "--native-frame" => out.native_frame = true,
                "--diagnose" => out.diagnose = true,
                "--allow-extensions" => out.allow_extensions = true,
                "--version" => out.version = true,
                "--help" => out.help = true,
                _ => return Err(ArgsError::UnknownOption(key)),
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty() {
        assert_eq!(Args::parse(Vec::<String>::new()).unwrap(), Args::default());
    }

    #[test]
    fn extensions_can_be_allowed_from_the_command_line() {
        assert!(!Args::parse(["--private"]).unwrap().allow_extensions);
        assert!(
            Args::parse(["--allow-extensions"])
                .unwrap()
                .allow_extensions
        );
    }

    #[test]
    fn urls_and_flags() {
        let args = Args::parse([
            "https://example.com",
            "--private",
            "--profile",
            "work",
            "--user-data-dir=C:\\Data Dir",
            "example.org",
        ])
        .unwrap();
        assert_eq!(args.urls, ["https://example.com", "example.org"]);
        assert!(args.private);
        assert_eq!(args.profile.as_deref(), Some("work"));
        assert_eq!(args.user_data_dir, Some(PathBuf::from("C:\\Data Dir")));
    }

    #[test]
    fn double_dash_ends_options() {
        let args = Args::parse(["--", "--not-an-option", "x"]).unwrap();
        assert_eq!(args.urls, ["--not-an-option", "x"]);
    }

    #[test]
    fn errors() {
        assert_eq!(
            Args::parse(["--profile"]),
            Err(ArgsError::MissingValue("--profile".into()))
        );
        assert_eq!(
            Args::parse(["--no-sandbox"]),
            Err(ArgsError::UnknownOption("--no-sandbox".into()))
        );
        assert_eq!(
            Args::parse(["--restart-of", "abc"]),
            Err(ArgsError::InvalidValue("--restart-of".into()))
        );
        assert_eq!(
            Args::parse(["--restart-of", "0"]),
            Err(ArgsError::InvalidValue("--restart-of".into()))
        );
    }

    #[test]
    fn chromium_switches_are_not_passed_through() {
        // The browser never forwards unknown switches to WebView2: options
        // like these must be rejected, not silently accepted.
        for switch in [
            "--disable-web-security",
            "--remote-debugging-port=9222",
            "--proxy-server=evil:1",
            "--ignore-certificate-errors",
        ] {
            assert!(
                matches!(Args::parse([switch]), Err(ArgsError::UnknownOption(_))),
                "{switch}"
            );
        }
    }

    #[test]
    fn restart_and_self_test() {
        let args = Args::parse(["--restart-of", "4242", "--self-test", "out.json"]).unwrap();
        assert_eq!(args.restart_of, Some(4242));
        assert!(!args.apply_update);
        assert!(Args::parse(["--apply-update"]).unwrap().apply_update);
        assert_eq!(args.self_test, Some(PathBuf::from("out.json")));
    }
}
