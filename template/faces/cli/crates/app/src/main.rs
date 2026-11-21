//! A command-line front end over the domain: one order, its events from standard input, its
//! final state on standard output.
//!
//! kit:example — replace the commands, keep the shape: parse at the edge into domain types,
//! bound every input before reading it, call the domain, write results with `writeln!`, and
//! end with an `ExitCode` (2: the input was wrong, 1: the domain refused it).

use std::io::{BufRead, Read as _, Write};
use std::process::ExitCode;

use clap::Parser;
use domain::{
    Order, OrderEvent, OrderId, Quantity, QuantityError, Symbol, SymbolError, TransitionError,
};

/// Longest accepted input line, in bytes: input is hostile until parsed.
const MAX_LINE: u64 = 256;
/// Most events read from one input.
const MAX_EVENTS: usize = 10_000;

/// Applies `fill <lots>` and `cancel` lines from standard input to one order and prints its
/// final state as `<state> <filled>/<quantity>`.
#[derive(Debug, Parser)]
#[command(version)]
struct Args {
    /// Instrument symbol: 1 to 16 of A-Z, 0-9, `_` and `-`.
    #[arg(long)]
    symbol: String,
    /// Order size in lots.
    #[arg(long)]
    quantity: u64,
}

#[derive(Debug, thiserror::Error)]
enum CliError {
    #[error("invalid --symbol")]
    Symbol(#[from] SymbolError),
    #[error("invalid --quantity")]
    Quantity(#[from] QuantityError),
    #[error("line {line}: {reason}")]
    Input { line: usize, reason: &'static str },
    #[error("line {line}: event rejected")]
    Rejected {
        line: usize,
        #[source]
        source: TransitionError,
    },
    #[error("more than {MAX_EVENTS} events")]
    TooMany,
    #[error("cannot read the input or write the result")]
    Io(#[from] std::io::Error),
}

impl CliError {
    /// 2 when the input is wrong, 1 when the domain refused a well-formed event or I/O failed.
    fn exit_code(&self) -> u8 {
        match self {
            Self::Symbol(_) | Self::Quantity(_) | Self::Input { .. } | Self::TooMany => 2,
            Self::Rejected { .. } | Self::Io(_) => 1,
        }
    }
}

fn main() -> ExitCode {
    let args = Args::parse();
    let mut stdout = std::io::stdout().lock();
    match run(&args, std::io::stdin().lock(), &mut stdout) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let mut text = format!("error: {error}");
            let mut source = std::error::Error::source(&error);
            while let Some(cause) = source {
                text.push_str(": ");
                text.push_str(&cause.to_string());
                source = cause.source();
            }
            writeln!(std::io::stderr(), "{text}").ok();
            ExitCode::from(error.exit_code())
        }
    }
}

fn run(args: &Args, mut input: impl BufRead, output: &mut impl Write) -> Result<(), CliError> {
    let mut order = Order::new(
        OrderId::new(uuid::Uuid::nil()),
        Symbol::try_new(args.symbol.clone())?,
        Quantity::try_new(args.quantity)?,
    );
    let mut line = String::new();
    let mut number = 0_usize;
    loop {
        line.clear();
        // One byte more than the limit is read, so an over-long line is seen, not cut.
        let read = (&mut input)
            .take(MAX_LINE.saturating_add(1))
            .read_line(&mut line)?;
        if read == 0 {
            break;
        }
        number = number.saturating_add(1);
        if number > MAX_EVENTS {
            return Err(CliError::TooMany);
        }
        if u64::try_from(read).unwrap_or(u64::MAX) > MAX_LINE {
            return Err(CliError::Input {
                line: number,
                reason: "line too long",
            });
        }
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        let event = parse(text).ok_or(CliError::Input {
            line: number,
            reason: "expected `fill <lots>` or `cancel`",
        })?;
        order.apply(event).map_err(|source| CliError::Rejected {
            line: number,
            source,
        })?;
    }
    writeln!(
        output,
        "{} {}/{}",
        order.state().as_str(),
        order.filled(),
        order.quantity()
    )?;
    Ok(())
}

/// `fill <lots>` or `cancel`, nothing else.
fn parse(line: &str) -> Option<OrderEvent> {
    let mut words = line.split_whitespace();
    let verb = words.next()?;
    let argument = words.next();
    if words.next().is_some() {
        return None;
    }
    match (verb, argument) {
        ("cancel", None) => Some(OrderEvent::Cancel),
        ("fill", Some(lots)) => Quantity::try_new(lots.parse().ok()?)
            .ok()
            .map(OrderEvent::Fill),
        (_, None | Some(_)) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Args, CliError, MAX_LINE, parse, run};
    use domain::OrderEvent;

    fn args(quantity: u64) -> Args {
        Args {
            symbol: "btc-usd".into(),
            quantity,
        }
    }

    fn output(quantity: u64, input: &str) -> Result<String, CliError> {
        let mut out = Vec::new();
        run(&args(quantity), input.as_bytes(), &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[test]
    fn events_are_applied_and_the_state_is_printed() {
        assert_eq!(output(10, "fill 4\n\nfill 6\n").unwrap(), "filled 10/10\n");
        assert_eq!(output(10, "fill 3\ncancel\n").unwrap(), "cancelled 3/10\n");
        assert_eq!(output(10, "").unwrap(), "open 0/10\n");
    }

    #[test]
    fn wrong_input_is_exit_code_2_and_a_refused_event_1() {
        let wrong = output(10, "fill\n").unwrap_err();
        assert!(matches!(wrong, CliError::Input { line: 1, .. }));
        assert_eq!(wrong.exit_code(), 2);
        let refused = output(10, "fill 11\n").unwrap_err();
        assert!(matches!(refused, CliError::Rejected { line: 1, .. }));
        assert_eq!(refused.exit_code(), 1);
        assert_eq!(output(0, "").unwrap_err().exit_code(), 2);
        let mut bad_symbol = args(1);
        bad_symbol.symbol = "a b".into();
        assert_eq!(
            run(&bad_symbol, &b""[..], &mut Vec::new())
                .unwrap_err()
                .exit_code(),
            2
        );
    }

    #[test]
    fn inputs_are_bounded() {
        let long = format!("fill {}\n", "1".repeat(usize::try_from(MAX_LINE).unwrap()));
        assert!(matches!(
            output(10, &long).unwrap_err(),
            CliError::Input {
                reason: "line too long",
                ..
            }
        ));
        let many = "\n".repeat(super::MAX_EVENTS + 1);
        assert!(matches!(output(10, &many).unwrap_err(), CliError::TooMany));
        assert_eq!(
            output(10, &"\n".repeat(super::MAX_EVENTS)).unwrap(),
            "open 0/10\n"
        );
    }

    #[test]
    fn only_the_two_verbs_parse() {
        assert_eq!(parse("cancel"), Some(OrderEvent::Cancel));
        assert!(matches!(parse("fill 2"), Some(OrderEvent::Fill(_))));
        for line in [
            "cancel now",
            "fill",
            "fill 0",
            "fill -1",
            "fill 2 3",
            "buy 2",
        ] {
            assert_eq!(parse(line), None, "{line}");
        }
    }
}
