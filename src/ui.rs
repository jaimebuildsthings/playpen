//! What `pen` prints while it gets a run going: a line per step (with a
//! spinner on a terminal), and warnings that stand out.

use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

static VERBOSE: AtomicBool = AtomicBool::new(false);

/// `-v`: pass Podman's own output through as it comes.
pub(crate) fn set_verbose(on: bool) {
    VERBOSE.store(on, Ordering::Relaxed);
}

pub(crate) fn verbose() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

/// How steps and warnings are drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Style {
    /// Colors in warnings and step marks.
    color: bool,
    /// A spinner while a step runs, and a mark when it ends. Off when other
    /// output may come in between, as with `-v`.
    animate: bool,
}

fn style_for(terminal: bool, no_color: bool, verbose: bool) -> Style {
    let color = terminal && !no_color;
    Style {
        color,
        animate: color && !verbose,
    }
}

fn style() -> Style {
    // https://no-color.org: set and not empty.
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
    style_for(std::io::stderr().is_terminal(), no_color, verbose())
}

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[1;33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

/// A warning: its first line is the heading. Plain: after `WARNING:`, the
/// rest lined up under it. In color: a yellow ⚠ and heading, the rest
/// indented under the heading.
fn warning_text(message: &str, color: bool) -> String {
    let mut lines = message.lines();
    let heading = lines.next().unwrap_or("");
    let (mut text, indent) = if color {
        (format!("{YELLOW}⚠ WARNING: {heading}{RESET}"), "  ")
    } else {
        (format!("WARNING: {heading}"), "         ")
    };
    for line in lines {
        text.push('\n');
        text.push_str(indent);
        text.push_str(line);
    }
    text.trim_end_matches(' ').to_string()
}

/// Print warnings, set apart from what came before.
pub(crate) fn warn(messages: &[String]) {
    let color = style().color;
    for message in messages {
        eprintln!("\n{}", warning_text(message, color));
    }
    if !messages.is_empty() {
        eprintln!();
    }
}

/// How a summary value is shown in color.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Tone {
    Plain,
    /// The safe choice of a setting that has a risky one: green.
    Safe,
    /// What the WARNING block at the end is also about: a yellow ⚠.
    Risky,
}

/// One line of a run's summary.
pub(crate) struct Row {
    pub(crate) label: &'static str,
    pub(crate) value: String,
    pub(crate) tone: Tone,
}

impl Row {
    pub(crate) fn new(label: &'static str, value: impl Into<String>) -> Row {
        Row {
            label,
            value: value.into(),
            tone: Tone::Plain,
        }
    }

    pub(crate) fn safe(label: &'static str, value: impl Into<String>) -> Row {
        Row {
            tone: Tone::Safe,
            ..Row::new(label, value)
        }
    }

    pub(crate) fn risky(label: &'static str, value: impl Into<String>) -> Row {
        Row {
            tone: Tone::Risky,
            ..Row::new(label, value)
        }
    }
}

/// Room for the longest label, `node_modules:`, and a space.
const LABEL_WIDTH: usize = 14;

/// The rows, values lined up; a value of several lines stays in its column.
/// In color, under a bold `playpen` and `title`, with dim labels.
fn summary_text(title: &str, rows: &[Row], color: bool) -> String {
    let mut text = String::new();
    if color {
        text.push_str(&format!("{BOLD}playpen{RESET} {DIM}·{RESET} {title}\n\n"));
    }
    for row in rows {
        let label = format!("{:LABEL_WIDTH$}", format!("{}:", row.label));
        let value = row.value.replace('\n', &format!("\n{:LABEL_WIDTH$}", ""));
        let line = match (color, row.tone) {
            (false, _) => format!("{label}{value}"),
            (true, Tone::Plain) => format!("{DIM}{label}{RESET}{value}"),
            (true, Tone::Safe) => format!("{DIM}{label}{RESET}{GREEN}{value}{RESET}"),
            (true, Tone::Risky) => format!("{DIM}{label}{RESET}{YELLOW}⚠ {value}{RESET}"),
        };
        text.push_str(&line);
        text.push('\n');
    }
    text
}

/// Print what a run is about to be, a setting a line. The title (what runs,
/// on which model) heads it on a terminal; the rows say it too.
pub(crate) fn summary(title: &str, rows: &[Row]) {
    eprintln!("{}", summary_text(title, rows, style().color));
}

/// How long a step took, when that is worth saying.
fn took(elapsed: Duration) -> String {
    match elapsed.as_secs() {
        0..=1 => String::new(),
        secs @ 2..=59 => format!(" ({secs}s)"),
        secs => format!(" ({}m {}s)", secs / 60, secs % 60),
    }
}

/// The line a finished step leaves on a terminal.
fn end_line(label: &str, ok: bool, elapsed: Duration) -> String {
    let mark = if ok {
        format!("{GREEN}✓{RESET}")
    } else {
        format!("{RED}✗{RESET}")
    };
    format!("{mark} {label}{DIM}{}{RESET}", took(elapsed))
}

const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// Back to the start of the line, and clear it.
const CLEAR: &str = "\r\x1b[2K";

/// One step of getting a run going. Drawn with a spinner on a terminal,
/// otherwise as one plain line when it starts. A step dropped before
/// [`Step::done`] has failed.
pub(crate) struct Step {
    label: String,
    started: Instant,
    spinner: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

impl Step {
    pub(crate) fn start(label: impl Into<String>) -> Step {
        let label = label.into();
        let spinner = if style().animate {
            let stop = Arc::new(AtomicBool::new(false));
            let (flag, text) = (stop.clone(), label.clone());
            let handle = std::thread::spawn(move || {
                for frame in FRAMES.iter().cycle() {
                    if flag.load(Ordering::Relaxed) {
                        break;
                    }
                    // Only drawing: a terminal that went away is no reason to stop.
                    let _ = write!(std::io::stderr(), "{CLEAR}{CYAN}{frame}{RESET} {text}");
                    std::thread::sleep(Duration::from_millis(80));
                }
            });
            Some((stop, handle))
        } else {
            eprintln!("playpen: {label}...");
            None
        };
        Step {
            label,
            started: Instant::now(),
            spinner,
        }
    }

    pub(crate) fn done(mut self) {
        self.end(true);
    }

    fn end(&mut self, ok: bool) {
        let Some((stop, handle)) = self.spinner.take() else {
            return;
        };
        stop.store(true, Ordering::Relaxed);
        // A spinner that panicked has nothing left to draw.
        let _ = handle.join();
        eprintln!("{CLEAR}{}", end_line(&self.label, ok, self.started.elapsed()));
    }
}

impl Drop for Step {
    fn drop(&mut self) {
        self.end(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spinner_and_colors_are_only_for_a_terminal_that_wants_them() {
        let animated = Style {
            color: true,
            animate: true,
        };
        assert_eq!(style_for(true, false, false), animated);
        let plain = Style {
            color: false,
            animate: false,
        };
        assert_eq!(style_for(false, false, false), plain);
        assert_eq!(style_for(true, true, false), plain);
        // With -v, Podman's output would break up the spinner's line.
        assert_eq!(
            style_for(true, false, true),
            Style {
                color: true,
                animate: false
            }
        );
    }

    #[test]
    fn a_warning_stands_out_and_lines_up() {
        let text = warning_text("first line\nsecond line\n", false);
        assert_eq!(text, "WARNING: first line\n         second line");
        let colored = warning_text("first line\nsecond line", true);
        assert_eq!(colored, "\x1b[1;33m⚠ WARNING: first line\x1b[0m\n  second line");
    }

    #[test]
    fn the_summary_lines_up_and_risky_values_stand_out() {
        let rows = [
            Row::new("Harness", "pi"),
            Row::risky("Persistence", "NONE"),
            Row::safe("GitHub", "off"),
            Row::new("Hidden", "2 files\nnote"),
        ];
        // Plain, the title is left out: the rows say it.
        assert_eq!(
            summary_text("pi", &rows, false),
            "Harness:      pi\nPersistence:  NONE\nGitHub:       off\nHidden:       2 files\n              note\n"
        );
        let colored = summary_text("pi · m", &rows, true);
        let lines: Vec<&str> = colored.lines().collect();
        assert_eq!(lines[0], "\x1b[1mplaypen\x1b[0m \x1b[2m·\x1b[0m pi · m");
        assert_eq!(lines[2], "\x1b[2mHarness:      \x1b[0mpi");
        assert_eq!(lines[3], "\x1b[2mPersistence:  \x1b[0m\x1b[1;33m⚠ NONE\x1b[0m");
        assert_eq!(lines[4], "\x1b[2mGitHub:       \x1b[0m\x1b[32moff\x1b[0m");
    }

    #[test]
    fn a_finished_step_is_marked_and_its_time_dimmed() {
        assert_eq!(
            end_line("building", true, Duration::from_secs(42)),
            "\x1b[32m✓\x1b[0m building\x1b[2m (42s)\x1b[0m"
        );
        assert!(end_line("building", false, Duration::ZERO).starts_with("\x1b[31m✗\x1b[0m building"));
    }

    #[test]
    fn only_a_long_step_says_how_long_it_took() {
        assert_eq!(took(Duration::from_millis(1900)), "");
        assert_eq!(took(Duration::from_secs(42)), " (42s)");
        assert_eq!(took(Duration::from_secs(72)), " (1m 12s)");
    }
}
