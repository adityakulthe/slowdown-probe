//! Command line entry point.

use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Duration;

use slowdown_probe::read::Source;
use slowdown_probe::report;
use slowdown_probe::serve::{listen, serve};
use slowdown_probe::work::{measure, Work};

const HELP: &str = "\
slowdown-probe: says what slowed this container, and when it cannot tell

Usage: slowdown-probe [--window 10s] [--json | --serve]

  --window TIME   how long to measure: 1500ms, 10s or 5m (from 1s to 1h, default 10s)
  --json          print one JSON object
  --serve         keep measuring; GET / and /metrics on the port in PORT (default 8080)
  --help          print this text
  --version       print the version

Run it inside the container you want to check. It uses about 2% of one CPU.
Exit code: 0 after a measurement, whatever the verdict; 2 for a wrong option; 1 for other errors.
";

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Version,
    Once { window: Duration, json: bool },
    Serve { window: Duration },
}

fn parse(args: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut window = Duration::from_secs(10);
    let (mut json, mut serve) = (false, false);
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--version" | "-V" => return Ok(Command::Version),
            "--json" => json = true,
            "--serve" => serve = true,
            "--window" => {
                let value = args.next().ok_or("--window needs a time, for example 10s")?;
                window = parse_window(&value)?;
            }
            _ => match arg.strip_prefix("--window=") {
                Some(value) => window = parse_window(value)?,
                None => return Err(format!("unknown option: {arg}")),
            },
        }
    }
    match (serve, json) {
        (true, true) => Err("--serve and --json cannot be used together".into()),
        (true, false) => Ok(Command::Serve { window }),
        (false, json) => Ok(Command::Once { window, json }),
    }
}

fn parse_window(text: &str) -> Result<Duration, String> {
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let millis_per_unit = match &text[digits.len()..] {
        "ms" => Some(1),
        "s" => Some(1_000),
        "m" => Some(60_000),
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

fn parse_port(value: Option<&str>) -> Result<u16, String> {
    value.map_or(Ok(8080), |v| {
        v.parse().ok().filter(|p| *p > 0).ok_or_else(|| format!("bad PORT {v:?}"))
    })
}

fn run(command: &Command) -> io::Result<()> {
    let out = match *command {
        Command::Help => HELP.to_string(),
        Command::Version => concat!("slowdown-probe ", env!("CARGO_PKG_VERSION"), "\n").to_string(),
        Command::Once { window, json } => {
            let r = measure(&Source::default(), Work::calibrate(), window);
            if json {
                report::json(&r)
            } else {
                report::text(&r)
            }
        }
        Command::Serve { window } => {
            let port = std::env::var_os("PORT").map(|p| p.to_string_lossy().into_owned());
            let port = parse_port(port.as_deref()).map_err(io::Error::other)?;
            let listener = listen(port)?;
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
    let command = match parse(std::env::args().skip(1)) {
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
        parse(list.iter().map(ToString::to_string))
    }

    #[test]
    fn options_are_parsed() {
        let once = |secs, json| Ok(Command::Once { window: Duration::from_secs(secs), json });
        assert_eq!(args(&[]), once(10, false));
        assert_eq!(args(&["--window", "2m", "--json"]), once(120, true));
        assert_eq!(args(&["--window=1500ms"]).map(|_| ()), Ok(()));
        assert_eq!(args(&["--json", "--help"]), Ok(Command::Help));
    }

    #[test]
    fn port_comes_from_the_environment() {
        assert_eq!(parse_port(None), Ok(8080));
        assert_eq!(parse_port(Some("3000")), Ok(3000));
        for bad in ["", "0", "70000", "x"] {
            assert!(parse_port(Some(bad)).is_err(), "{bad}");
        }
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
