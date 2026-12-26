use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use std::collections::HashMap;
use std::io::Write;

use crate::config::RepoEntry;
use crate::output::{self, Outcome};

/// Returns true if stdout is a terminal (interactive session).
pub fn is_interactive() -> bool {
    use std::io::IsTerminal;
    std::io::stdout().is_terminal()
}

/// Result status of a single repo operation.
pub enum RepoStatus {
    Ok(String),
    Skip(String),
    Fail(String),
}

/// Split a failure into its error and the `hint:` lines that follow it.
///
/// When every repo fails for the same reason — no ssh agent, a CI token the
/// server refuses — the hint is the same for each, so it is printed once
/// after the list rather than under every repo.
fn split_hint(msg: &str) -> (&str, Option<&str>) {
    match msg.split_once("\nhint: ") {
        Some((error, hint)) => (error, Some(hint)),
        None => (msg, None),
    }
}

fn note_hint(hints: &mut Vec<String>, hint: Option<&str>) {
    if let Some(hint) = hint {
        if !hints.iter().any(|h| h == hint) {
            hints.push(hint.to_string());
        }
    }
}

/// Run `op` on each of `entries` through [`run_parallel`] — the shape every
/// multi-repo command shares — and fail with "N repo(s) failed to `verb`" if
/// any did.
pub fn run_entries<F>(
    heading: &str,
    verb: &str,
    entries: &[RepoEntry],
    interactive: bool,
    op: F,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> anyhow::Result<()>
where
    F: Fn(&RepoEntry) -> RepoStatus + Send + Sync,
{
    let by_name: HashMap<&str, &RepoEntry> =
        entries.iter().map(|e| (e.directory.as_str(), e)).collect();
    let names: Vec<String> = entries.iter().map(|e| e.directory.clone()).collect();
    let failed = run_parallel(
        heading,
        &names,
        interactive,
        |name| op(by_name[name]),
        out,
        err,
    )?;
    if failed > 0 {
        anyhow::bail!("{} repo(s) failed to {}", failed, verb);
    }
    Ok(())
}

/// Run operations on repos in parallel with a live-updating display on TTY,
/// or sequentially to a writer for non-TTY / tests. A directory inside another
/// of `names` waits for that one, which may replace everything in it.
///
/// `interactive`: when true, use indicatif progress bars directly on stderr.
/// An empty `heading` prints none. Returns the number of failures.
pub fn run_parallel<F>(
    heading: &str,
    names: &[String],
    interactive: bool,
    op: F,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> anyhow::Result<usize>
where
    F: Fn(&str) -> RepoStatus + Send + Sync,
{
    if names.is_empty() {
        return Ok(0);
    }

    if interactive {
        run_interactive(heading, names, &op)
    } else {
        if !heading.is_empty() {
            writeln!(out, "{}", heading)?;
        }
        run_sequential(names, &op, out, err)
    }
}

/// The names whose operation is over.
#[derive(Default)]
struct Finished {
    names: std::sync::Mutex<std::collections::HashSet<String>>,
    changed: std::sync::Condvar,
}

impl Finished {
    /// Wait for every one of `names` whose directory `name` is inside.
    fn wait_for_outer(&self, names: &[String], name: &str) {
        let inside = std::path::Path::new(name);
        let outer: Vec<&String> = names
            .iter()
            // As paths: two spellings of one directory don't wait for each other.
            .filter(|other| {
                let other = std::path::Path::new(other);
                other != inside && inside.starts_with(other)
            })
            .collect();
        let done = self.names.lock().unwrap();
        let _done = self
            .changed
            .wait_while(done, |done| !outer.iter().all(|o| done.contains(*o)))
            .unwrap();
    }
}

/// Says `name` is over when dropped: a panic must not leave others waiting.
struct Done<'a> {
    finished: &'a Finished,
    name: &'a str,
}

impl Drop for Done<'_> {
    fn drop(&mut self) {
        if let Ok(mut names) = self.finished.names.lock() {
            names.insert(self.name.to_string());
        }
        self.finished.changed.notify_all();
    }
}

fn run_interactive<F>(heading: &str, names: &[String], op: &F) -> anyhow::Result<usize>
where
    F: Fn(&str) -> RepoStatus + Send + Sync,
{
    let mp = MultiProgress::new();

    // Heading line: none under a header of the caller's own.
    if !heading.is_empty() {
        let header = mp.add(ProgressBar::new_spinner());
        header.set_style(ProgressStyle::with_template("{msg}").unwrap());
        header.set_message(heading.to_string());
        header.finish();
    }

    // Create a progress bar per repo
    let bars: Vec<ProgressBar> = names
        .iter()
        .map(|name| {
            let pb = mp.add(ProgressBar::new_spinner());
            pb.set_style(
                ProgressStyle::with_template("  {spinner:.cyan} {msg}")
                    .unwrap()
                    .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]),
            );
            pb.set_message(format!("{:<24} waiting", name));
            pb.enable_steady_tick(std::time::Duration::from_millis(80));
            pb
        })
        .collect();

    let finished = Finished::default();
    let failed = std::sync::atomic::AtomicUsize::new(0);
    let hints = std::sync::Mutex::new(Vec::new());
    // The bars are drawn on stderr, by threads of their own.
    let style = output::current();
    let color = style.stderr;

    std::thread::scope(|s| {
        let handles: Vec<_> = names
            .iter()
            .zip(bars.iter())
            .map(|(name, pb)| {
                let failed = &failed;
                let hints = &hints;
                let finished = &finished;
                s.spawn(move || {
                    output::set(style);
                    let _done = Done { finished, name };
                    finished.wait_for_outer(names, name);
                    pb.set_message(format!("{:<24} running...", name));
                    let result = op(name);
                    // The line's own indent comes from the result line.
                    let done_style = ProgressStyle::with_template("{msg}").unwrap();
                    pb.set_style(done_style);
                    match &result {
                        RepoStatus::Ok(msg) => {
                            pb.finish_with_message(output::result_line(Outcome::Ok, msg, color))
                        }
                        RepoStatus::Skip(msg) => {
                            pb.finish_with_message(output::result_line(Outcome::Skip, msg, color))
                        }
                        RepoStatus::Fail(msg) => {
                            failed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let (error, hint) = split_hint(msg);
                            note_hint(&mut hints.lock().unwrap(), hint);
                            pb.finish_with_message(output::result_line(
                                Outcome::Fail,
                                error,
                                color,
                            ));
                        }
                    }
                })
            })
            .collect();

        for h in handles {
            h.join().unwrap();
        }
    });

    for hint in hints.into_inner().unwrap() {
        eprintln!("{}", output::hint(&hint, color));
    }
    Ok(failed.load(std::sync::atomic::Ordering::Relaxed))
}

fn run_sequential<F>(
    names: &[String],
    op: &F,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> anyhow::Result<usize>
where
    F: Fn(&str) -> RepoStatus + Send + Sync,
{
    let mut failed = 0;
    let mut hints = Vec::new();
    let (color_out, color_err) = (output::stdout(), output::stderr());
    for name in names {
        let result = op(name);
        match &result {
            RepoStatus::Ok(msg) => {
                writeln!(out, "{}", output::result_line(Outcome::Ok, msg, color_out))?
            }
            RepoStatus::Skip(msg) => writeln!(
                out,
                "{}",
                output::result_line(Outcome::Skip, msg, color_out)
            )?,
            RepoStatus::Fail(msg) => {
                let (error, hint) = split_hint(msg);
                note_hint(&mut hints, hint);
                writeln!(
                    err,
                    "{}",
                    output::result_line(Outcome::Fail, error, color_err)
                )?;
                failed += 1;
            }
        }
    }
    for hint in hints {
        writeln!(err, "{}", output::hint(&hint, color_err))?;
    }
    Ok(failed)
}

#[cfg(test)]
mod tests {
    use super::{run_parallel, RepoStatus};

    #[test]
    fn prints_a_shared_hint_once_after_the_failures() {
        let names = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let failed = run_parallel(
            "Pulling...",
            &names,
            false,
            |name| match name {
                "c" => RepoStatus::Fail("c: fatal: other".to_string()),
                _ => RepoStatus::Fail(format!(
                    "{}: fatal: denied\nhint: load the key\nhint: then retry",
                    name
                )),
            },
            &mut out,
            &mut err,
        )
        .unwrap();
        assert_eq!(failed, 3);
        assert_eq!(
            String::from_utf8(err).unwrap(),
            "  FAIL  a: fatal: denied\n  FAIL  b: fatal: denied\n  FAIL  c: fatal: other\n\
             hint: load the key\nhint: then retry\n"
        );
    }

    #[test]
    fn a_directory_inside_another_waits_for_it() {
        let names: Vec<String> = ["a/b/c", "a/b", "a", "ab"].map(String::from).to_vec();
        let order = std::sync::Mutex::new(Vec::new());
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run_parallel(
            "",
            &names,
            true,
            |name| {
                if name != "a/b/c" {
                    std::thread::sleep(std::time::Duration::from_millis(30));
                }
                order.lock().unwrap().push(name.to_string());
                RepoStatus::Ok(name.to_string())
            },
            &mut out,
            &mut err,
        )
        .unwrap();
        let mut order = order.into_inner().unwrap();
        order.retain(|name| name != "ab");
        assert_eq!(order, ["a", "a/b", "a/b/c"]);
    }

    #[test]
    fn two_spellings_of_a_directory_do_not_wait_for_each_other() {
        let names: Vec<String> = ["d/x", "d//x", "d/./x", "d/x/"].map(String::from).to_vec();
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let done = |name: &str| RepoStatus::Ok(name.to_string());
            let _ = run_parallel("", &names, true, done, &mut out, &mut err);
            let _ = tell.send(());
        });
        told.recv_timeout(std::time::Duration::from_secs(20))
            .expect("it ends");
    }
}
