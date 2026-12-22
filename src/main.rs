//! Command line entry point.

use std::ffi::OsString;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::process::ExitCode;
use std::time::Duration;

use slowdown_probe::read::Source;
use slowdown_probe::report;
use slowdown_probe::serve::{listen, serve};
use slowdown_probe::work::{measure, Work};

const HELP: &str = "\
slowdown-probe: says what slowed this container, and when it cannot tell

Usage: slowdown-probe [--window 10s] [--json | --serve [--port N] [--listen IP]]

  --window TIME   how long to measure: 1500ms, 10s or 5m (from 1s to 1h, default 10s)
  --json          print one JSON object
  --serve         keep measuring and answer GET / and GET /metrics
  --port N        port for --serve (default: PORT from the environment, or else 8080)
  --listen IP     address for --serve; :: is every address (default: every address when the
                  port comes from PORT, or else only 127.0.0.1)
  --help          print this text
  --version       print the version

Run it inside the container you want to check. It uses 2 to 3% of one CPU.
Exit code: 0 after a measurement, whatever the verdict; 2 for a wrong option; 1 for other errors.
";

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Version,
    Once { window: Duration, json: bool },
    Serve { window: Duration, port: Option<u16>, listen: Option<IpAddr> },
}

fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut window = Duration::from_secs(10);
    let (mut json, mut serve) = (false, false);
    let (mut port, mut listen) = (None, None);
    let mut args = args.into_iter().map(|arg| {
        arg.into_string().map_err(|arg| format!("option is not valid UTF-8: {}", arg.display()))
    });
    while let Some(arg) = args.next().transpose()? {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let takes_value = matches!(name, "--window" | "--port" | "--listen");
        if inline.is_some() && !takes_value {
            return Err(format!("unknown option: {arg}"));
        }
        let mut value = || match inline.clone() {
            Some(value) => Ok(value),
            None => args.next().transpose()?.ok_or_else(|| format!("{name} needs a value")),
        };
        match name {
            "--help" | "-h" => return Ok(Command::Help),
            "--version" | "-V" => return Ok(Command::Version),
            "--json" => json = true,
            "--serve" => serve = true,
            "--window" => window = parse_window(&value()?)?,
            "--port" => port = Some(parse_port(&value()?)?),
            "--listen" => {
                let value = value()?;
                listen = Some(value.parse().map_err(|_| format!("bad address {value:?}"))?);
            }
            _ => return Err(format!("unknown option: {arg}")),
        }
    }
    match (serve, json) {
        (true, true) => Err("--serve and --json cannot be used together".into()),
        (true, false) => Ok(Command::Serve { window, port, listen }),
        (false, _) if port.is_some() || listen.is_some() => {
            Err("--port and --listen only work with --serve".into())
        }
        (false, json) => Ok(Command::Once { window, json }),
    }
}

fn parse_window(text: &str) -> Result<Duration, String> {
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let millis_per_unit = match &text[digits.len()..] {
        "ms" => Some(1),
        "s" => Some(1_000),
        "m" => Some(60_000),
        "h" => Some(3_600_000),
        _ => None,
    };
    digits
        .parse::<u64>()
        .ok()
        .zip(millis_per_unit)
        .and_then(|(n, unit)| n.checked_mul(unit))
        .filter(|ms| (1_000..=3_600_000).contains(ms))
        .map(Duration::from_millis)
        .ok_or_else(|| format!("bad window {text:?}: use a time from 1s to 1h, for example 10s"))
}

fn parse_port(text: &str) -> Result<u16, String> {
    text.parse().ok().filter(|p| *p > 0).ok_or_else(|| format!("bad port {text:?}"))
}

/// Where to listen. A platform that sets PORT expects a public service; otherwise the numbers
/// stay on this machine unless the user asks for more.
fn address(
    port: Option<u16>,
    listen: Option<IpAddr>,
    env: Option<&str>,
) -> Result<SocketAddr, String> {
    let (port, usual) = match (port, env) {
        (Some(port), _) => (port, IpAddr::from(Ipv4Addr::LOCALHOST)),
        (None, Some(text)) => (parse_port(text)?, IpAddr::from(Ipv6Addr::UNSPECIFIED)),
        (None, None) => (8080, IpAddr::from(Ipv4Addr::LOCALHOST)),
    };
    Ok(SocketAddr::new(listen.unwrap_or(usual), port))
}

fn run(command: &Command) -> io::Result<()> {
    let out = match *command {
        Command::Help => HELP.to_string(),
        Command::Version => concat!("slowdown-probe ", env!("CARGO_PKG_VERSION"), "\n").to_string(),
        Command::Once { window, json } => {
            let r = measure(&Source::default(), Work::calibrate(&Source::default()), window);
            if json {
                report::json(&r)
            } else {
                report::text(&r)
            }
        }
        Command::Serve { window, port, listen: ip } => {
            let env = std::env::var_os("PORT").map(|p| p.to_string_lossy().into_owned());
            let address = address(port, ip, env.as_deref()).map_err(io::Error::other)?;
            let listener = listen(address)?;
            print(&format!("listening on {}\n", listener.local_addr()?))?;
            return serve(&listener, Source::default(), window);
        }
    };
    print(&out)
}

fn print(out: &str) -> io::Result<()> {
    io::stdout().lock().write_all(out.as_bytes())
}

fn main() -> ExitCode {
    let command = match parse(std::env::args_os().skip(1)) {
        Ok(command) => command,
        Err(message) => return fail(&message, 2),
    };
    match run(&command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(&e.to_string(), 1),
    }
}

fn fail(message: &str, code: u8) -> ExitCode {
    // Nothing useful is left to do if stderr is closed too.
    writeln!(io::stderr(), "slowdown-probe: {message}").unwrap_or_default();
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Command, String> {
        parse(list.iter().map(OsString::from))
    }

    #[test]
    fn options_are_parsed() {
        let once = |secs, json| Ok(Command::Once { window: Duration::from_secs(secs), json });
        assert_eq!(args(&[]), once(10, false));
        assert_eq!(args(&["--window", "2m", "--json"]), once(120, true));
        assert_eq!(args(&["--window=1500ms"]).map(|_| ()), Ok(()));
        // The longest time, as the help text writes it.
        assert_eq!(args(&["--window", "1h"]), once(3_600, false));
        assert_eq!(args(&["--json", "--help"]), Ok(Command::Help));
    }

    #[test]
    fn the_numbers_stay_on_this_machine_unless_asked() {
        let at = |port, listen: Option<&str>, env| {
            address(port, listen.map(|l| l.parse().unwrap()), env).map(|a| a.to_string())
        };
        assert_eq!(at(None, None, None).unwrap(), "127.0.0.1:8080");
        assert_eq!(at(None, None, Some("3000")).unwrap(), "[::]:3000");
        // PORT may belong to the application in the same container.
        assert_eq!(at(Some(9000), None, Some("3000")).unwrap(), "127.0.0.1:9000");
        assert_eq!(at(None, Some("::"), None).unwrap(), "[::]:8080");
        assert_eq!(at(None, Some("10.0.0.1"), Some("3000")).unwrap(), "10.0.0.1:3000");
        for bad in ["", "0", "70000", "x"] {
            assert!(at(None, None, Some(bad)).is_err(), "{bad}");
            assert!(args(&["--serve", "--port", bad]).is_err(), "{bad}");
        }
        assert_eq!(at(Some(9000), None, Some("x")).unwrap(), "127.0.0.1:9000");
    }

    #[test]
    fn serve_options_are_parsed() {
        let window = Duration::from_secs(10);
        let serve = |port, listen| Ok(Command::Serve { window, port, listen });
        assert_eq!(args(&["--serve"]), serve(None, None));
        let all = ["--serve", "--port=81", "--listen", "::"];
        assert_eq!(args(&all), serve(Some(81), Some(Ipv6Addr::UNSPECIFIED.into())));
        assert!(args(&["--port", "81"]).is_err(), "useless without --serve");
        assert!(args(&["--serve", "--listen", "localhost"]).is_err());
        assert!(args(&["--serve=1"]).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn an_argument_that_is_not_text_is_a_wrong_option() {
        use std::os::unix::ffi::OsStringExt;
        assert!(parse([OsString::from_vec(vec![b'-', 0xff])]).is_err());
    }

    #[test]
    fn bad_options_are_refused() {
        for bad in ["0s", "500ms", "2h", "10", "s", "-5s", "99999999999999999999s", "", "9é"] {
            assert!(args(&["--window", bad]).is_err(), "{bad}");
        }
        assert!(args(&["--window"]).is_err());
        assert!(args(&["--jsn"]).is_err());
        assert!(args(&["--serve", "--json"]).is_err());
    }
}
