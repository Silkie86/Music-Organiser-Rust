//! How long the app takes to start: one `[Start]` line in the log once the window has drawn its first frame, with the
//! time each step took, so a slow start on Solomon's PC says where its time went. And what the app says, or does, when
//! there's no window to say it in: the data folder isn't there, the window couldn't open, or it stopped with an error.

use std::cell::RefCell;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use mo_app::log;

/// The steps so far: what each was and how long it took, from when the app started.
struct Steps {
    started: Instant,
    last: Instant,
    done: Vec<(&'static str, Duration)>,
    said: bool,
}

thread_local! {
    static STEPS: RefCell<Option<Steps>> = const { RefCell::new(None) };
}

/// The app starts now (the first thing `main` does). Only the window's thread keeps the steps.
pub fn begin() {
    let now = Instant::now();
    STEPS.with(|s| *s.borrow_mut() = Some(Steps { started: now, last: now, done: Vec::new(), said: false }));
}

/// The step called `what` has just finished: it took the time since the last step did.
pub fn step(what: &'static str) {
    STEPS.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut()
            && !s.said
        {
            let now = Instant::now();
            s.done.push((what, now - s.last));
            s.last = now;
        }
    });
}

/// The window has drawn a frame: the first time, the `[Start]` line goes in the log.
pub fn frame_drawn() {
    let line = STEPS.with(|s| {
        let mut s = s.borrow_mut();
        let s = s.as_mut().filter(|s| !s.said)?;
        let now = Instant::now();
        s.done.push(("first frame", now - s.last));
        s.said = true;
        Some(line(now - s.started, &s.done))
    });
    if let Some(line) = line {
        log::info("Start", &line);
    }
}

/// The `[Start]` line: the whole time, then each step's own, in the order they ran.
fn line(total: Duration, steps: &[(&str, Duration)]) -> String {
    let parts: Vec<String> = steps.iter().map(|(what, took)| format!("{what} {}", ms(*took))).collect();
    format!("Window drawn {} after the app started: {}", secs(total), parts.join(", "))
}

fn ms(d: Duration) -> String {
    format!("{} ms", d.as_millis())
}

fn secs(d: Duration) -> String {
    format!("{:.2} s", d.as_secs_f64())
}

/// What to do when the data folder was moved to a drive that isn't there at start.
pub enum Missing {
    /// Look again (the drive was just plugged in).
    TryAgain,
    /// Open on the old copy in the first folder, knowing changes made now stay there.
    UseOldCopy,
    /// Don't open the app.
    Close,
}

/// Asks, before the window opens and before any file of the app is opened, what to do about a moved data folder that
/// can't be found (F-2): `problem` is why. Windows' own buttons (Yes, No, Cancel) carry the three choices.
pub fn data_folder_missing(problem: &str) -> Missing {
    // Only a folder a move left its note in is an old copy. Where the installer started the data elsewhere, the first
    // folder holds nothing (DA-4), or only what runs opened on it since have written (the whole-app review of 26 Nov,
    // BD-3).
    let no = if mo_app::paths::first_is_old_copy() {
        "No: open on the old copy. It is from before the move, and changes made now stay in it, not in the moved \
         folder."
            .to_owned()
    } else if mo_app::paths::first_has_data() {
        format!(
            "No: open on what's in {}. Changes made now stay there, not in the folder that can't be found.",
            mo_app::paths::first_dir().display()
        )
    } else {
        "No: open with no data at all. Your data is all in the folder that can't be found, and anything done now \
         stays apart from it."
            .to_owned()
    };
    let answer = rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Warning)
        .set_title(format!("{}: data folder not found", mo_app::product::NAME))
        .set_description(format!(
            "{problem}.\n\nYes: look again (plug the drive in first).\n{no}\nCancel: close the app."
        ))
        .set_buttons(rfd::MessageButtons::YesNoCancel)
        .show();
    match answer {
        rfd::MessageDialogResult::Yes => Missing::TryAgain,
        rfd::MessageDialogResult::No => Missing::UseOldCopy,
        _ => Missing::Close,
    }
}

/// Given to the copy the app starts by itself once its graphics card was lost ([`AfterError::OpenAgain`]).
pub const OPENED_AGAIN: &str = "--opened-again";

/// A copy that was opened again and loses its card as well isn't opened a third time, unless it had run this long: a
/// driver that keeps failing would have the app open and close for ever.
const STEADY: Duration = Duration::from_secs(120);

/// How much of an error the box says, in characters: the log has all of it.
const MOST_SAID: usize = 300;

/// What the app does once its window couldn't open, or stopped with an error ([`after_error`]).
#[derive(Debug, PartialEq, Eq)]
pub enum AfterError {
    /// It opens again by itself: the graphics card was lost, and a new copy finds it again.
    OpenAgain,
    /// It says these words in a box of the system's own. An installed copy has no console, and there's no window left:
    /// without them the app would just be gone.
    Say(String),
}

/// What to do about `error`, which the window ended with (or couldn't open with). `opened_again` says whether this copy
/// was started by the app itself ([`OPENED_AGAIN`]).
pub fn after_error(error: &str, opened_again: bool) -> AfterError {
    let (up, drawn) =
        STEPS.with(|s| s.borrow().as_ref().map_or((Duration::ZERO, false), |s| (s.started.elapsed(), s.said)));
    let log = log::current().and_then(|l| l.path());
    let lost = crate::gpu::lost();
    // The window's own error only says that it couldn't be drawn, not that the card is behind it.
    let why = lost.map_or_else(|| error.to_owned(), |why| format!("The graphics card was lost: {why}"));
    let after = what_after(&why, log, drawn, lost.is_some(), opened_again && up < STEADY);
    if after == AfterError::OpenAgain {
        log::info("App", "The graphics card was lost: the app opens again by itself once everything is written");
    }
    after
}

/// [`after_error`], given what it asks: the log's file, whether the window ever drew a frame, whether the graphics card
/// was lost, and whether the app has only just opened again by itself.
fn what_after(error: &str, log: Option<&Path>, drawn: bool, card_lost: bool, just_opened_again: bool) -> AfterError {
    if drawn && card_lost && !just_opened_again {
        return AfterError::OpenAgain;
    }
    let name = mo_app::product::NAME;
    let mut words = if drawn {
        format!("{name} had to close: its window can't be drawn any more.")
    } else {
        format!("{name} couldn't open its window.")
    };
    // Only its first line, and not all of a very long one.
    let why: String = error.lines().next().unwrap_or_default().trim().chars().take(MOST_SAID).collect();
    if !why.is_empty() {
        words += &format!("\n\n{why}");
    }
    words += "\n\nUpdating the graphics card's driver may help.";
    if let Some(log) = log {
        words += &format!(" The log says more: {}", log.display());
    }
    AfterError::Say(words)
}

impl AfterError {
    /// Does it: the last thing the app does, once everything is written and another copy may open.
    pub fn go(self) {
        let words = match self {
            AfterError::Say(words) => words,
            AfterError::OpenAgain => {
                let Err(e) = start_again(&[OPENED_AGAIN]) else { return };
                let name = mo_app::product::NAME;
                format!("{name} had to close: the graphics card stopped. It couldn't open again by itself: {e}")
            }
        };
        // Shown by a program of its own, so this copy ends now: what still runs in it (a scan, a reading) would go on
        // for as long as the box is up, beside the copy opened next.
        if start_again(&[SAY_ERROR, &words]).is_err() {
            show_box(true, &words);
        }
    }
}

/// Starts this program with `args`, cut loose from this copy as a DAW the app opens is. Each of `args` arrives as it
/// is here, whatever is in it (spaces, quotes, lines).
fn start_again(args: &[&str]) -> std::io::Result<()> {
    mo_app::shell::run(&mo_app::shell::Launch {
        program: std::env::current_exe()?.display().to_string(),
        args: args.iter().map(|&a| a.to_owned()).collect(),
        raw: false,
        check: mo_app::shell::Check::Started,
    })
}

/// Given with the words of a box, to a copy that shows it and nothing else ([`box_asked`]): why the app closed.
const SAY_ERROR: &str = "--say-error";
/// The same for a box that only tells something ([`waiting_box`]).
const SAY: &str = "--say";

/// The box this copy was started to show, if it was: whether it's an error's, and its words.
pub fn box_asked(args: &[String]) -> Option<(bool, &str)> {
    let [flag, words] = args else { return None };
    match flag.as_str() {
        SAY_ERROR => Some((true, words)),
        SAY => Some((false, words)),
        _ => None,
    }
}

/// Says `words` in a box of the system's own, and waits until it goes: whether its OK was pressed.
pub fn show_box(error: bool, words: &str) -> bool {
    let shown = rfd::MessageDialog::new()
        .set_level(if error { rfd::MessageLevel::Error } else { rfd::MessageLevel::Info })
        .set_title(mo_app::product::NAME)
        .set_description(words)
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
    shown == rfd::MessageDialogResult::Ok
}

/// The box that says the app waits for its graphics card ([`waiting_box`]). It goes when this does.
pub struct WaitingBox(Option<Child>);

/// Says that the app waits for its graphics card, for up to `longest`: it was opened again by itself, and there's no
/// window to say it in. Shown by a program of its own, as nothing else can take such a box away again.
pub fn waiting_box(longest: Duration) -> WaitingBox {
    let words = format!(
        "Waiting for the graphics card to come back (up to {} seconds).\n\nOK opens {} now, with slower drawing.",
        longest.as_secs(),
        mo_app::product::NAME
    );
    let shown = std::env::current_exe().and_then(|exe| {
        let mut command = Command::new(exe);
        command.args([SAY, &words]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        command.spawn()
    });
    if let Err(e) = &shown {
        log::warning("Graphics", &format!("Couldn't say that the app waits for the graphics card: {e}"));
    }
    WaitingBox(shown.ok())
}

impl WaitingBox {
    /// Whether its OK has been pressed (its copy ends with 0 then, see `main`). Not when it went another way, or couldn't be shown: the app waits on then.
    pub fn pressed(&mut self) -> bool {
        self.0.as_mut().is_some_and(|b| matches!(b.try_wait(), Ok(Some(ended)) if ended.success()))
    }
}

impl Drop for WaitingBox {
    fn drop(&mut self) {
        if let Some(b) = &mut self.0 {
            let _ = b.kill();
            let _ = b.wait();
        }
    }
}

/// The card a copy that was opened again starts with: why the app went and came back by itself. `with_card`: the
/// graphics card was back in time ([`crate::gpu::choose`]).
pub fn say_opened_again(feed: &mo_app::activity::Feed, with_card: bool) {
    let mut why =
        "The graphics card stopped answering (a new driver, a reset, or its memory was full), and the window can't go \
         on after that. Anything still running then, such as a scan or a backup, was stopped."
            .to_owned();
    if !with_card {
        why += " The card isn't back yet, so drawing is slower: close the app and open it again later.";
    }
    feed.notice(&format!("{} opened again by itself", mo_app::product::NAME), &why);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_names_every_step_in_order() {
        let steps = [("settings", Duration::from_millis(160)), ("graphics card", Duration::from_millis(2400))];
        assert_eq!(
            line(Duration::from_millis(2600), &steps),
            "Window drawn 2.60 s after the app started: settings 160 ms, graphics card 2400 ms"
        );
    }

    // The review of 20 Dec: a window that couldn't open ended the app without a word (ZT#3), and so did a graphics
    // card that was reset (ZJ#0).
    #[test]
    fn a_window_that_stops_opens_again_or_says_why() {
        let log = Path::new("logs/session.log");
        let AfterError::Say(words) = what_after("No card\nand a lot more", Some(log), false, false, false) else {
            panic!("it's said")
        };
        assert_eq!(
            words,
            format!(
                "{} couldn't open its window.\n\nNo card\n\nUpdating the graphics card's driver may help. The log says \
                 more: {}",
                mo_app::product::NAME,
                log.display()
            )
        );
        // The card was lost with the window up: a new copy finds it again. Not when it's only just done that.
        assert_eq!(what_after("lost", Some(log), true, true, false), AfterError::OpenAgain);
        let AfterError::Say(words) = what_after("lost", None, true, true, true) else { panic!("not for ever") };
        assert!(words.contains("had to close"), "{words}");
        assert!(!words.contains("log"), "{words}");
        // Any other error isn't the card's, and a window that never drew wouldn't draw the next time either.
        assert!(matches!(what_after("else", None, true, false, false), AfterError::Say(_)));
        assert!(matches!(what_after("lost", None, false, true, false), AfterError::Say(_)));
        let AfterError::Say(words) = what_after(&"x".repeat(5000), None, true, false, false) else { panic!("said") };
        assert!(words.len() < 500, "the box isn't filled: {}", words.len());
    }

    // The review of 22 Dec (LINKS#2): the box is shown by a copy started for it alone, given its words as they are.
    #[test]
    fn a_copy_started_for_a_box_shows_those_words_and_nothing_else() {
        let args = |list: &[&str]| list.iter().map(|&a| a.to_owned()).collect::<Vec<_>>();
        let words = "DAWmate had to close.\n\n\"No card\" in C:\\My logs\\";
        assert_eq!(box_asked(&args(&[SAY_ERROR, words])), Some((true, words)));
        assert_eq!(box_asked(&args(&[SAY, "--opened-again"])), Some((false, "--opened-again")));
        for other in [&[][..], &[SAY], &[OPENED_AGAIN], &["song.flp", words], &[SAY, words, "more"]] {
            assert_eq!(box_asked(&args(other)), None, "{other:?}");
        }
    }

    #[test]
    fn only_the_first_frame_is_told() {
        begin();
        step("settings");
        frame_drawn();
        step("late");
        STEPS.with(|s| {
            let s = s.borrow();
            let s = s.as_ref().unwrap();
            assert!(s.said);
            let names: Vec<&str> = s.done.iter().map(|(w, _)| *w).collect();
            assert_eq!(names, ["settings", "first frame"]);
        });
    }
}
