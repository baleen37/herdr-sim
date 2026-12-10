//! The diff pane, laid out like Claude Code desktop's: a checkout's
//! uncommitted changes or a PR's, every file's diff in one scroll under its
//! own header, foldable, and the changed files as a tree beside it. `c`
//! types a comment on a line into the agent's prompt. `d` in the Changes
//! panel swaps the panel for it on the right two thirds of the tab; `q` swaps
//! the panel back.

use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant, SystemTime};

use serde_json::json;

use syntect::easy::HighlightLines;
use syntect::highlighting::{Theme, ThemeSet};
use syntect::parsing::SyntaxSet;

use crate::changes::{
    DIM, Event, FOR_PANE, GREEN, RED, RESET, SELECTED, call, cols, cut, fit_wide,
    listen_for_clicks, reopen, size, wait_gone,
};

/// The environment variable naming what to show: `checkout:<dir>` or
/// `pr:<url>`.
pub const SOURCE: &str = "HERDR_SIM_DIFF_SOURCE";
/// How often a checkout's diff is read again, so an agent's edits show up.
const WATCH: Duration = Duration::from_secs(2);
/// Quiet ticks between full re-reads, which also find new untracked files.
const RESCAN_TICKS: u32 = 5;
/// How long a PR's saved diff is kept unopened.
const SAVED_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const CYAN: &str = "\x1b[38;2;137;220;235m";
const YELLOW: &str = "\x1b[38;2;249;226;175m";
const BOLD: &str = "\x1b[1m";
/// How long a note stays in the hint line.
const FLASH: Duration = Duration::from_secs(4);
/// Added and removed lines' backgrounds, as delta tints them.
const ADDED_BG: &str = "\x1b[48;2;33;58;43m";
const REMOVED_BG: &str = "\x1b[48;2;63;34;44m";
/// The cursor's line: plain, added and removed.
const CURSOR: &str = "\x1b[48;2;42;43;61m";
const ADDED_CURSOR: &str = "\x1b[48;2;46;84;60m";
const REMOVED_CURSOR: &str = "\x1b[48;2;92;44;60m";
/// A file's header under the cursor, and the tree's file when it has focus.
const HEADER_CURSOR: &str = "\x1b[48;2;69;71;90m";
/// The band standing for unchanged lines between hunks.
const HUNK_BG: &str = "\x1b[48;2;36;37;54m";
/// The file tree's sidebar.
const SIDEBAR: &str = "\x1b[48;2;24;24;37m";

/// One file of a unified diff.
#[derive(Debug, PartialEq, Clone)]
struct File {
    path: String,
    /// `M`odified, `A`dded, `D`eleted or `R`enamed.
    status: char,
    added: usize,
    removed: usize,
    rows: Vec<Row>,
}

/// A line of a file's diff, with its numbers in the old and new file.
#[derive(Debug, PartialEq, Clone)]
struct Row {
    kind: Kind,
    old: usize,
    new: usize,
    text: String,
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Kind {
    /// A hunk's start; its text is the hunk header's context.
    Hunk,
    Context,
    Added,
    Removed,
}

/// Which side the keys move in.
#[derive(PartialEq, Clone, Copy)]
enum Focus {
    Files,
    Diff,
}

/// A line of the one scroll: file `.0`'s header when `.1` is `None`, else
/// its `.1`th diff line.
type At = (usize, Option<usize>);

/// The `.1` of the blank line between two files.
const GAP: usize = usize::MAX;

/// Runs the pane until `q`. A PR's last diff is saved in `saved`.
pub fn run(saved: &Path) -> anyhow::Result<()> {
    let source = std::env::var(SOURCE).unwrap_or_default();
    let me = std::env::var("HERDR_PANE_ID").ok();
    // The right two thirds of the tab, once the panel it replaces has gone.
    if let Some(me) = &me {
        wait_gone();
        fit_wide(me);
    }
    let (events_in, events) = mpsc::channel::<Event>();
    let wake = events_in.clone();
    let mut watch = crate::watch::Watch::new(events_in.clone());
    if let (Some(watch), Some(dir)) = (watch.as_mut(), source.strip_prefix("checkout:")) {
        watch.add(dir);
    }
    listen_for_clicks(events_in);
    // Loading the syntaxes takes a moment; start now, off this thread.
    std::thread::spawn(|| {
        highlighting();
    });
    // Highlighted files come back from a worker, each with the version of
    // the diff it was made from; a newer version stops the worker.
    let (coloured_in, coloured) = mpsc::channel::<(usize, u64, Vec<Shown>)>();
    let latest = Arc::new(AtomicU64::new(0));
    let mut version = 0u64;
    // A PR's diff is a second away on GitHub: the last one saved shows at
    // once, the fresh one when it arrives.
    let (fetched_in, fetched) = mpsc::channel::<(String, Option<Vec<File>>)>();
    let (mut title, mut files) = match source.strip_prefix("pr:") {
        Some(url) => {
            let path = saved_path(saved, url);
            let last = load_saved(&path)
                .unwrap_or_else(|| (format!("{url} {DIM}· loading…{RESET}"), Vec::new()));
            let (url, wake) = (url.to_string(), wake.clone());
            std::thread::spawn(move || {
                let _ = fetched_in.send(fetch_pr(&url, &path));
                let _ = wake.send(Event::Wake);
            });
            last
        }
        // The title and the diff come from separate git calls; ask both at
        // once.
        None => {
            let asked = source.clone();
            let title = std::thread::spawn(move || title(&asked));
            let files = read(&source);
            (title.join().unwrap_or_default(), files)
        }
    };
    let mut cursor = 0usize;
    let mut scroll = 0usize;
    let mut focus = Focus::Diff;
    let mut tree_shown = true;
    let mut pending_g = false;
    // What a checkout looked like when last read, and quiet ticks since.
    let mut last_print = 0u64;
    let mut quiet = 0u32;
    // Files folded to their header, by path, so a re-read keeps them so.
    let mut folded: HashSet<String> = HashSet::new();
    // A comment being written: where it points, and its text so far.
    let mut comment: Option<(String, Vec<u8>)> = None;
    // A note in the hint line for a moment: a comment sent, or why not.
    let mut flash: Option<(String, Instant)> = None;
    // Each file's lines, plain until the worker has highlighted them: made
    // again for each version of the diff.
    let mut shown: Vec<Vec<Shown>> = Vec::new();
    let mut built = None;
    loop {
        let (rows, width) = size();
        let body = rows.saturating_sub(2);
        // Too narrow, the tree goes (and the focus with it) until the pane widens.
        let tree_on = tree_on(tree_shown, width);
        if !tree_on {
            focus = Focus::Diff;
        }
        if let Ok((fresh_title, fresh)) = fetched.try_recv() {
            title = fresh_title;
            if let Some(fresh) = fresh.filter(|fresh| *fresh != files) {
                files = fresh;
                version += 1;
            }
        }
        if built != Some(version) {
            built = Some(version);
            latest.store(version, Ordering::Relaxed);
            shown = files.iter().map(|f| diff_lines(f, false)).collect();
            let (done, wake, all, made_from, latest) = (
                coloured_in.clone(),
                wake.clone(),
                files.clone(),
                version,
                latest.clone(),
            );
            std::thread::spawn(move || {
                for (i, file) in all.iter().enumerate() {
                    if latest.load(Ordering::Relaxed) != made_from {
                        return;
                    }
                    let _ = done.send((i, made_from, diff_lines(file, true)));
                    let _ = wake.send(Event::Wake);
                }
            });
        }
        while let Ok((i, made_from, lines)) = coloured.try_recv() {
            if made_from == version {
                shown[i] = lines;
            }
        }
        let at = layout(&files, &shown, &folded);
        cursor = cursor.min(at.len().saturating_sub(1));
        // The blank line between files is no place for the cursor: the
        // header after it is.
        if at.get(cursor).is_some_and(|a| a.1 == Some(GAP)) {
            cursor += 1;
        }
        scroll = follow(
            &at,
            cursor,
            scroll.min(at.len().saturating_sub(body / 2)),
            body,
        );
        let selected = at.get(cursor).map_or(0, |a| a.0);
        let tree = tree(&files);
        let bottom = match (&comment, &flash) {
            (Some((place, text)), _) => {
                let room = width.saturating_sub(cols(place) + 30);
                format!(
                    " {place} {DIM}›{RESET} {}█  {DIM}⏎ send · ⌫ when empty: cancel{RESET}",
                    tail(&String::from_utf8_lossy(text), room)
                )
            }
            (None, Some((note, at))) if at.elapsed() < FLASH => format!(" {note}"),
            _ if focus == Focus::Files => format!(
                " {}",
                hints(
                    &[
                        ("j/k", "file"),
                        ("⏎", "diff"),
                        ("o", "fold"),
                        ("c", "comment"),
                        ("e", "edit"),
                        ("z", "hide"),
                        ("tab", "switch"),
                    ],
                    width.saturating_sub(1)
                )
            ),
            _ => format!(
                " {}",
                hints(
                    &[
                        ("j/k", "line"),
                        ("^d/^u", "page"),
                        ("]/[", "change"),
                        ("f/F", "file"),
                        ("o", "fold"),
                        ("c", "comment"),
                        ("e", "edit"),
                        ("z", "files"),
                        ("tab", "switch"),
                    ],
                    width.saturating_sub(1)
                )
            ),
        };
        let view = View {
            files: &files,
            shown: &shown,
            at: &at,
            folded: &folded,
            cursor,
            scroll,
            focus,
            tree_shown: tree_on,
            rows,
            width,
        };
        draw(&title, &tree, &bottom, view);
        let event = events.recv_timeout(WATCH);
        // While a comment is written, keys are its text.
        if let Ok(Event::Key(key)) = &event
            && let Some((place, text)) = comment.as_mut()
        {
            match *key {
                b'\r' | b'\n' => {
                    let said = String::from_utf8_lossy(text).trim().to_string();
                    if !said.is_empty() {
                        flash = Some((send_comment(place, &said), Instant::now()));
                    }
                    comment = None;
                }
                127 | 8 if text.is_empty() => comment = None,
                127 | 8 => {
                    let mut kept = String::from_utf8_lossy(text).into_owned();
                    kept.pop();
                    *text = kept.into_bytes();
                }
                // Ctrl-u clears it.
                21 => text.clear(),
                // Bytes of UTF-8 as well as ASCII.
                key @ b' '.. => text.push(key),
                _ => {}
            }
            continue;
        }
        // A file picked: its header at the top.
        let header = |f: usize| at.iter().position(|&a| a == (f, None)).unwrap_or(0);
        let pick = |f: usize, cursor: &mut usize, scroll: &mut usize| {
            if f < files.len() {
                *cursor = header(f);
                *scroll = *cursor;
            }
        };
        let fold = |folded: &mut HashSet<String>, f: usize| {
            if let Some(file) = files.get(f)
                && !folded.remove(&file.path)
            {
                folded.insert(file.path.clone());
            }
        };
        let row = |i: usize| at.get(i).and_then(|&a| row_at(&shown, a));
        let changed =
            |i: usize| row(i).is_some_and(|r| matches!(r.kind, Kind::Added | Kind::Removed));
        // Where a run of changed lines starts.
        let starts = |i: usize| changed(i) && (i == 0 || !changed(i - 1));
        let last = at.len().saturating_sub(1);
        // gg: a first g waits for the second.
        let after_g = std::mem::take(&mut pending_g);
        match event {
            Ok(Event::Key(b'q')) => break,
            Ok(Event::Key(b'g')) if !after_g => pending_g = true,
            // gg / G: the first or last file in the tree, the top or end of
            // the diff.
            Ok(Event::Key(b'g')) => cursor = 0,
            Ok(Event::Key(b'G')) if focus == Focus::Files => {
                pick(files.len().saturating_sub(1), &mut cursor, &mut scroll)
            }
            Ok(Event::Key(b'G')) => cursor = last,
            // e: the file in the editor, at the line under the cursor or,
            // on a header, the file's first.
            Ok(Event::Key(b'e')) => {
                if let (Some(dir), Some(file)) =
                    (source.strip_prefix("checkout:"), files.get(selected))
                {
                    let line = (cursor..at.len())
                        .take_while(|&i| at[i].0 == selected)
                        .filter_map(row)
                        .find(|r| r.kind != Kind::Hunk)
                        // The working tree's number; a removed line has none.
                        .map_or(1, |r| if r.new > 0 { r.new } else { r.old.max(1) });
                    edit(dir, &file.path, line);
                }
            }
            // c: a comment on the line under the cursor, or on the file
            // from the tree, for the agent.
            Ok(Event::Key(b'c')) => {
                if let Some(file) = files.get(selected) {
                    let line = row(cursor).filter(|_| focus == Focus::Diff);
                    comment = Some((place(&file.path, line), Vec::new()));
                }
            }
            // o, or Enter on a header: the file folded to its header, or
            // unfolded.
            Ok(Event::Key(b'o')) => {
                fold(&mut folded, selected);
                cursor = header(selected);
            }
            Ok(Event::Key(b'\r' | b'\n')) if focus == Focus::Files => focus = Focus::Diff,
            Ok(Event::Key(b'\r' | b'\n')) if at.get(cursor).is_some_and(|a| a.1.is_none()) => {
                fold(&mut folded, selected)
            }
            // z hides the file tree, or shows it again with the focus in it.
            Ok(Event::Key(b'z')) => {
                tree_shown = !tree_shown;
                focus = if tree_shown && width >= TREE_MIN {
                    Focus::Files
                } else {
                    Focus::Diff
                };
            }
            Ok(Event::Key(b'\t')) if tree_on => {
                focus = if focus == Focus::Files {
                    Focus::Diff
                } else {
                    Focus::Files
                };
            }
            Ok(Event::Key(b'j')) if focus == Focus::Files => {
                pick(selected + 1, &mut cursor, &mut scroll)
            }
            Ok(Event::Key(b'k')) if focus == Focus::Files => {
                pick(selected.saturating_sub(1), &mut cursor, &mut scroll)
            }
            Ok(Event::Key(b'j')) => cursor = (cursor + 1).min(last),
            Ok(Event::Key(b'k')) => {
                cursor = cursor.saturating_sub(1);
                if at.get(cursor).is_some_and(|a| a.1 == Some(GAP)) {
                    cursor = cursor.saturating_sub(1);
                }
            }
            // Vim's scrolling, wherever the focus: Ctrl-d/u (or d/u) half a
            // screen, Ctrl-f/b (or space) a screen, the cursor along; Ctrl-e/y
            // a line; ]/[ the next or previous run of changed lines.
            Ok(Event::Key(4 | b'd')) => {
                cursor = (cursor + body / 2).min(last);
                scroll += body / 2;
            }
            Ok(Event::Key(21 | b'u')) => {
                cursor = cursor.saturating_sub(body / 2);
                scroll = scroll.saturating_sub(body / 2);
            }
            Ok(Event::Key(6 | b' ')) => {
                cursor = (cursor + body).min(last);
                scroll += body;
            }
            Ok(Event::Key(2)) => {
                cursor = cursor.saturating_sub(body);
                scroll = scroll.saturating_sub(body);
            }
            Ok(Event::Key(5)) => {
                scroll = (scroll + 1).min(last);
                cursor = into_view(&at, cursor, scroll, body);
            }
            Ok(Event::Key(25)) => {
                scroll = scroll.saturating_sub(1);
                cursor = into_view(&at, cursor, scroll, body);
            }
            Ok(Event::Key(b']')) => {
                cursor = (cursor + 1..at.len())
                    .find(|&i| starts(i))
                    .unwrap_or(cursor)
            }
            Ok(Event::Key(b'[')) => {
                cursor = (0..cursor).rev().find(|&i| starts(i)).unwrap_or(cursor)
            }
            // f / F: the next or previous file, whichever box has focus.
            Ok(Event::Key(b'f')) => pick(selected + 1, &mut cursor, &mut scroll),
            Ok(Event::Key(b'F')) => pick(selected.saturating_sub(1), &mut cursor, &mut scroll),
            Ok(Event::Scroll(by)) => {
                scroll = scroll.saturating_add_signed(by).min(last);
                cursor = into_view(&at, cursor, scroll, body);
            }
            // A click picks a file in the tree, or a line of the diff; on a
            // header, the sticky one too, it folds the file.
            Ok(Event::Press { x, y }) => {
                if tree_on && x > diff_width(width, tree_on) {
                    focus = Focus::Files;
                    // Below the sidebar's title row.
                    let offset = list_offset(&tree, selected, body.saturating_sub(1));
                    let i = (y + offset).checked_sub(3);
                    if let Some(Some(f)) = i.and_then(|i| tree.get(i)).map(|t| t.1) {
                        pick(f, &mut cursor, &mut scroll);
                    }
                } else if let Some(i) = y.checked_sub(2) {
                    focus = Focus::Diff;
                    let sticky = at.get(scroll).filter(|a| a.1.is_some()).map(|a| a.0);
                    match sticky {
                        Some(f) if i == 0 => {
                            fold(&mut folded, f);
                            pick(f, &mut cursor, &mut scroll);
                        }
                        _ if scroll + i < at.len() => {
                            cursor = scroll + i;
                            if at[cursor].1.is_none() {
                                fold(&mut folded, at[cursor].0);
                            }
                        }
                        _ => {}
                    }
                }
            }
            // A checkout is read again when its files change: file-system
            // events, or without them an mtime fingerprint each tick; and
            // every few quiet ticks regardless.
            Ok(Event::Wake) | Err(_) if source.starts_with("checkout:") => {
                let dir = source.trim_start_matches("checkout:");
                let changed = match &watch {
                    Some(watch) => watch.take(dir),
                    None => {
                        let print = fingerprint(dir, &files);
                        std::mem::replace(&mut last_print, print) != print
                    }
                };
                quiet += u32::from(event.is_err());
                if !changed && quiet < RESCAN_TICKS {
                    continue;
                }
                quiet = 0;
                let fresh = read(&source);
                if fresh != files {
                    files = fresh;
                    version += 1;
                }
            }
            Ok(_) | Err(_) => {}
        }
    }
    // The Changes panel back in this pane's place.
    if let (Some(me), Ok(agent)) = (me, std::env::var(FOR_PANE)) {
        reopen(&agent, &me);
    }
    Ok(())
}

/// Where a comment on `row` of `path` points: `path:12`, the old number for
/// a removed line, the bare path for a header or a gap.
fn place(path: &str, row: Option<&Row>) -> String {
    match row {
        Some(r) if r.kind == Kind::Removed => format!("{path}:{} (removed)", r.old),
        Some(r) if r.kind != Kind::Hunk => format!("{path}:{}", r.new),
        _ => path.to_string(),
    }
}

/// What a comment says in the agent's prompt.
fn comment_text(place: &str, said: &str) -> String {
    format!("{place} — {said} ")
}

/// Types a comment into the agent's prompt, unsubmitted, so more can join
/// it before it is sent; and the note saying so, or why not.
fn send_comment(place: &str, said: &str) -> String {
    let Ok(agent) = std::env::var(FOR_PANE) else {
        return format!("{YELLOW}no agent pane to send to here{RESET}");
    };
    let text = comment_text(place, said);
    match call("pane.send_text", json!({ "pane_id": agent, "text": text })) {
        Some(_) => format!("{GREEN}✓{RESET} in the agent's prompt, unsent: {place}"),
        None => format!("{RED}the agent's pane did not take it{RESET}"),
    }
}

/// The top bar: the branch and what it is compared with.
fn title(source: &str) -> String {
    if let Some(dir) = source.strip_prefix("checkout:") {
        let branch = Command::new("git")
            .args(["-C", dir, "branch", "--show-current"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        return format!("{branch} {DIM}· uncommitted{RESET}");
    }
    let Some(url) = source.strip_prefix("pr:") else {
        return String::new();
    };
    let refs = crate::gh(
        &["pr", "view", url, "--json", "baseRefName,headRefName"],
        None,
    )
    .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok());
    match refs {
        Some(v) => format!(
            "{} {DIM}→{RESET} {}",
            v["baseRefName"].as_str().unwrap_or(""),
            v["headRefName"].as_str().unwrap_or("")
        ),
        None => url.to_string(),
    }
}

/// A cheap summary of a checkout's state: the modification times of its
/// index and of the files in its diff. Unchanged, the diff is too (bar new
/// untracked files).
fn fingerprint(dir: &str, files: &[File]) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    let modified = |path: &Path| std::fs::metadata(path).and_then(|m| m.modified()).ok();
    modified(&Path::new(dir).join(".git/index")).hash(&mut hash);
    for file in files {
        file.path.hash(&mut hash);
        modified(&Path::new(dir).join(&file.path)).hash(&mut hash);
    }
    hash.finish()
}

/// The checkout's diff `source` names, split into files.
fn read(source: &str) -> Vec<File> {
    source
        .strip_prefix("checkout:")
        .map_or_else(Vec::new, |dir| files(&checkout_diff(dir)))
}

/// `diff`'s files in path order, as the tree shows them, so keys move
/// through the tree.
fn files(diff: &str) -> Vec<File> {
    let mut files = parse(diff);
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

/// A PR's title and files from GitHub, saved at `path` for the next time it
/// opens; no files when GitHub could not be asked. The title is asked
/// alongside the diff.
fn fetch_pr(url: &str, path: &Path) -> (String, Option<Vec<File>>) {
    let source = format!("pr:{url}");
    let title = std::thread::spawn(move || title(&source));
    let diff = crate::gh(&["pr", "diff", url, "--color", "never"], None)
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    let title = title.join().unwrap_or_default();
    if let Some(diff) = &diff {
        save(path, &title, diff);
    }
    (title, diff.as_deref().map(files))
}

/// Where a PR's diff is saved: `o-r-pull-7.json` for
/// `https://github.com/o/r/pull/7`.
fn saved_path(dir: &Path, url: &str) -> PathBuf {
    let name = url
        .trim_start_matches("https://github.com/")
        .replace('/', "-");
    dir.join(format!("{name}.json"))
}

fn load_saved(path: &Path) -> Option<(String, Vec<File>)> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    Some((v["title"].as_str()?.to_string(), files(v["diff"].as_str()?)))
}

/// Saves a PR's title and diff, dropping others unopened for `SAVED_FOR`.
fn save(path: &Path, title: &str, diff: &str) {
    let Some(dir) = path.parent() else {
        return;
    };
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(
        path,
        serde_json::json!({ "title": title, "diff": diff }).to_string(),
    );
    let old = |p: &Path| {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .is_ok_and(|t| SystemTime::now().duration_since(t).unwrap_or_default() > SAVED_FOR)
    };
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if old(&entry.path()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The checkout's uncommitted changes against `HEAD`, new untracked files
/// included, as one unified diff.
fn checkout_diff(dir: &str) -> String {
    // Paths as they are, not C-quoted, so non-ASCII names parse.
    let git = |args: &[&str]| {
        Command::new("git")
            .args(["-c", "core.quotePath=false", "-C", dir])
            .args(args)
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    };
    let mut diff = git(&["diff", "HEAD", "--no-color", "--no-ext-diff"]);
    let untracked = git(&["ls-files", "-z", "--others", "--exclude-standard"]);
    for file in untracked.split('\0').filter(|f| !f.is_empty()) {
        diff += &git(&["diff", "--no-index", "--no-color", "--", "/dev/null", file]);
    }
    diff
}

/// Splits a unified diff into its files, numbering their lines.
fn parse(diff: &str) -> Vec<File> {
    let mut files: Vec<File> = Vec::new();
    let (mut old, mut new) = (0, 0);
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            // `a/path b/path`; the `+++` line, if any, names it better.
            let path = rest.rsplit(" b/").next().unwrap_or(rest);
            let path = clean(&unquote(path.trim_start_matches("\"b/")));
            files.push(File {
                path,
                status: 'M',
                added: 0,
                removed: 0,
                rows: Vec::new(),
            });
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if file.rows.is_empty() && !line.starts_with("@@") {
            // The file's header lines.
            if line.starts_with("new file") {
                file.status = 'A';
            } else if line.starts_with("deleted file") {
                file.status = 'D';
            } else if line.starts_with("rename from") {
                file.status = 'R';
            } else if let Some(path) = line
                .strip_prefix("+++ b/")
                .or_else(|| line.strip_prefix("+++ \"b/"))
            {
                file.path = clean(&unquote(path));
            } else if let Some(path) = line
                .strip_prefix("--- a/")
                .or_else(|| line.strip_prefix("--- \"a/"))
                && file.status == 'D'
            {
                file.path = clean(&unquote(path));
            }
            continue;
        }
        // Tabs stay: TSV columns are split on them; drawing expands them.
        let text = clean(line.get(1..).unwrap_or(""));
        let row = |kind, old, new, text| Row {
            kind,
            old,
            new,
            text,
        };
        match line.chars().next() {
            Some('@') => {
                // `@@ -old,n +new,m @@ context`
                let mut nums = line.split(' ').skip(1);
                old = start(nums.next());
                new = start(nums.next());
                let context = line.splitn(3, "@@").nth(2).unwrap_or("").trim().to_string();
                file.rows.push(row(Kind::Hunk, old, new, context));
            }
            Some('+') => {
                file.added += 1;
                file.rows.push(row(Kind::Added, 0, new, text));
                new += 1;
            }
            Some('-') => {
                file.removed += 1;
                file.rows.push(row(Kind::Removed, old, 0, text));
                old += 1;
            }
            Some(' ') => {
                file.rows.push(row(Kind::Context, old, new, text));
                old += 1;
                new += 1;
            }
            _ => {}
        }
    }
    files
}

/// `text` safe to draw: control characters (bar tab) become `�`, so a file
/// cannot send escape sequences to the terminal or break the layout.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() && c != '\t' {
                '\u{fffd}'
            } else {
                c
            }
        })
        .collect()
}

/// A path git C-quoted (the rest of `"…"`, opening quote already gone):
/// octal byte escapes and `\"`, `\\`, `\t`, `\n` undone. Others as is.
fn unquote(path: &str) -> String {
    let Some(inner) = path.strip_suffix('"') else {
        return path.to_string();
    };
    let mut bytes = Vec::new();
    let mut chars = inner.bytes().peekable();
    while let Some(b) = chars.next() {
        if b != b'\\' {
            bytes.push(b);
            continue;
        }
        match chars.next() {
            Some(d @ b'0'..=b'7') => {
                let mut n = u32::from(d - b'0');
                for _ in 0..2 {
                    if let Some(&d @ b'0'..=b'7') = chars.peek() {
                        n = n * 8 + u32::from(d - b'0');
                        chars.next();
                    }
                }
                bytes.push(n as u8);
            }
            Some(b't') => bytes.push(b'\t'),
            Some(b'n') => bytes.push(b'\n'),
            Some(other) => bytes.push(other),
            None => {}
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The first line number in a hunk header's `-12,3` or `+12,3`.
fn start(range: Option<&str>) -> usize {
    range
        .and_then(|r| r.get(1..)?.split(',').next()?.parse().ok())
        .unwrap_or(0)
}

/// Opens `path` in `dir` at `line` in the user's editor, zoomed over this
/// pane; quitting the editor comes back here, the diff already re-read.
fn edit(dir: &str, path: &str, line: usize) {
    let Ok(me) = std::env::var("HERDR_PANE_ID") else {
        // In the Herdr desktop app (its terminals carry HC_TERMINAL_ID), the
        // same `--edit-pane` opens beside this one, zoomed, through herdr-app.
        // Not inline: this pane's input thread would take the editor's keys.
        if std::env::var("HC_TERMINAL_ID").is_ok() {
            edit_in_app(dir, path, line);
        }
        return;
    };
    call(
        "plugin.pane.open",
        serde_json::json!({
            "plugin_id": "baleen37.herdr-sim", "entrypoint": "edit", "placement": "zoomed",
            "target_pane_id": me, "cwd": dir, "focus": true,
            "env": { "HERDR_SIM_EDIT_FILE": path, "HERDR_SIM_EDIT_LINE": line.to_string() },
        }),
    );
}

fn edit_in_app(dir: &str, path: &str, line: usize) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let open = serde_json::json!({
        "argv": [
            "env",
            format!("HERDR_SIM_EDIT_FILE={path}"),
            format!("HERDR_SIM_EDIT_LINE={line}"),
            exe,
            "--edit-pane",
        ],
        "folder": dir,
        "place": "right",
    });
    std::thread::spawn(move || {
        let opened = Command::new("herdr-app")
            .args(["do", "terminal.open", &open.to_string()])
            .output();
        let pane = opened
            .ok()
            .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok())
            .and_then(|v| v["pane"].as_str().map(String::from));
        if let Some(pane) = pane {
            let zoom = serde_json::json!({ "pane": pane });
            let _ = Command::new("herdr-app")
                .args(["do", "pane.zoom", &zoom.to_string()])
                .output();
        }
    });
}

/// The `edit` pane: the file in the user's editor at the line. The login
/// shell gives PATH, VISUAL and EDITOR as the user set them, whatever the
/// shell is; the editor itself runs without a shell, so no quoting matters.
pub fn edit_pane() -> anyhow::Result<()> {
    let file = std::env::var("HERDR_SIM_EDIT_FILE")?;
    let line = std::env::var("HERDR_SIM_EDIT_LINE").unwrap_or_else(|_| "1".into());
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    let login = Command::new(&shell)
        .args(["-l", "-c", "env"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let var = |name: &str| {
        login
            .lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix('=').map(String::from))
            .or_else(|| std::env::var(name).ok())
            .filter(|v| !v.is_empty())
    };
    let editor = var("VISUAL")
        .or_else(|| var("EDITOR"))
        .unwrap_or_else(|| "vi".into());
    let mut words = editor.split_whitespace();
    let program = words.next().unwrap_or("vi");
    let mut command = Command::new(program);
    command.args(words).arg(format!("+{line}")).arg(&file);
    if let Some(path) = var("PATH") {
        command.env("PATH", path);
    }
    command.status()?;
    Ok(())
}

/// The narrowest pane that shows the file tree: the tree takes at least 24
/// columns, and the diff keeps 36 beside it.
const TREE_MIN: usize = 60;

/// Whether the file tree shows: asked for (`z`), and the pane wide enough.
fn tree_on(tree_shown: bool, width: usize) -> bool {
    tree_shown && width >= TREE_MIN
}

/// The diff box's width; the file tree, if shown, takes the rest.
fn diff_width(width: usize, tree_shown: bool) -> usize {
    if !tree_shown {
        return width;
    }
    width.saturating_sub((width * 2 / 5).clamp(24, 36))
}

/// A diff line as drawn: the row, and its text split into coloured runs.
struct Shown {
    row: Row,
    spans: Vec<(String, String)>,
}

/// The syntaxes and colour theme highlighting uses, loaded once: bat's
/// syntaxes, as syntect's own lack TypeScript, Kotlin, Nix, TOML and more.
fn highlighting() -> &'static (SyntaxSet, Theme) {
    static LOADED: OnceLock<(SyntaxSet, Theme)> = OnceLock::new();
    LOADED.get_or_init(|| {
        let themes = ThemeSet::load_defaults();
        let theme = themes.themes["base16-ocean.dark"].clone();
        (two_face::syntax::extra_newlines(), theme)
    })
}

/// A file's diff as reviewr shows it: unchanged runs summarised, each line
/// with its number, its text highlighted for the file's language when
/// `colour`.
fn diff_lines(file: &File, colour: bool) -> Vec<Shown> {
    // CSV and TSV: each column its own colour, as Rainbow CSV does.
    let delimiter = match Path::new(&file.path).extension().and_then(|e| e.to_str()) {
        Some(e) if e.eq_ignore_ascii_case("csv") => Some(','),
        Some(e) if e.eq_ignore_ascii_case("tsv") => Some('\t'),
        _ => None,
    };
    let mut colours = (colour && delimiter.is_none()).then(|| {
        let (syntaxes, theme) = highlighting();
        let syntax = Path::new(&file.path)
            .extension()
            .and_then(|e| syntaxes.find_syntax_by_extension(&e.to_string_lossy()))
            .or_else(|| {
                let name = file.path.rsplit('/').next().unwrap_or(&file.path);
                syntaxes.find_syntax_by_extension(name)
            })
            .unwrap_or_else(|| syntaxes.find_syntax_plain_text());
        (HighlightLines::new(syntax, theme), syntaxes)
    });
    let mut out = Vec::new();
    // Where the new file's lines stand after the last hunk shown.
    let mut next = 1;
    for row in &file.rows {
        if row.kind == Kind::Hunk {
            let skipped = row.new.saturating_sub(next);
            if skipped > 0 {
                let row = Row {
                    kind: Kind::Hunk,
                    old: 0,
                    new: skipped,
                    text: String::new(),
                };
                out.push(Shown {
                    row,
                    spans: Vec::new(),
                });
            }
            continue;
        }
        if row.kind != Kind::Removed {
            next = row.new + 1;
        }
        // Old and new lines run through one highlighter in diff order: close
        // enough for a diff, and what a reader sees.
        let plain = || vec![(String::new(), row.text.clone())];
        if let Some(delimiter) = delimiter.filter(|_| colour) {
            out.push(Shown {
                row: row.clone(),
                spans: columns(&row.text, delimiter),
            });
            continue;
        }
        let Some((colours, syntaxes)) = colours.as_mut() else {
            out.push(Shown {
                row: row.clone(),
                spans: plain(),
            });
            continue;
        };
        let line = format!("{}\n", row.text);
        let spans = colours
            .highlight_line(&line, syntaxes)
            .map(|runs| {
                runs.into_iter()
                    .map(|(style, text)| {
                        let c = style.foreground;
                        (
                            format!("\x1b[38;2;{};{};{}m", c.r, c.g, c.b),
                            text.trim_end_matches('\n').to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_else(|_| plain());
        out.push(Shown {
            row: Row {
                kind: row.kind,
                old: row.old,
                new: row.new,
                text: row.text.clone(),
            },
            spans,
        });
    }
    out
}

/// Columns a tab takes when drawn.
const TAB_COLS: usize = 4;

/// Colours for CSV columns, in turn.
const COLUMN_COLOURS: [&str; 6] = [
    "\x1b[38;2;137;180;250m",
    "\x1b[38;2;166;227;161m",
    "\x1b[38;2;249;226;175m",
    "\x1b[38;2;203;166;247m",
    "\x1b[38;2;137;220;235m",
    "\x1b[38;2;250;179;135m",
];

/// A CSV line as coloured runs, a colour per column, the delimiters dim.
/// Quoted fields keep their delimiters.
fn columns(line: &str, delimiter: char) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut column = 0;
    for c in line.chars() {
        if c == '"' {
            quoted = !quoted;
        }
        if c == delimiter && !quoted {
            let colour = COLUMN_COLOURS[column % COLUMN_COLOURS.len()];
            out.push((colour.to_string(), std::mem::take(&mut field)));
            out.push((DIM.to_string(), c.to_string()));
            column += 1;
        } else {
            field.push(c);
        }
    }
    let colour = COLUMN_COLOURS[column % COLUMN_COLOURS.len()];
    out.push((colour.to_string(), field));
    out
}

/// Coloured runs cut to `width` columns, each run's colour on `bg`; and the
/// columns used.
fn paint(spans: &[(String, String)], width: usize, bg: &str) -> (String, usize) {
    let mut out = String::new();
    let mut used = 0;
    for (colour, text) in spans {
        out += &format!("{colour}{bg}");
        for c in text.chars() {
            let (c, w) = match c {
                '\t' => (' ', TAB_COLS),
                c if c.is_ascii() => (c, 1),
                c => (c, cols(&c.to_string())),
            };
            if used + w > width {
                out += "…";
                return (out + RESET, width);
            }
            if c == ' ' && w > 1 {
                out += &" ".repeat(w);
            } else {
                out.push(c);
            }
            used += w;
        }
    }
    (out + RESET, used)
}

/// The changed files as a tree: a row per folder, then its files, each row
/// with the file it is, if any.
fn tree(files: &[File]) -> Vec<(String, Option<usize>)> {
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by(|&a, &b| files[a].path.cmp(&files[b].path));
    let mut out = Vec::new();
    let mut dir_shown: Option<&str> = None;
    for i in order {
        let (dir, _) = files[i].path.rsplit_once('/').unwrap_or(("", ""));
        if !dir.is_empty() && dir_shown != Some(dir) {
            out.push((format!("{dir}/"), None));
        }
        dir_shown = Some(dir);
        out.push((String::new(), Some(i)));
    }
    out
}

/// The first tree row shown, so the selected file is in view.
fn list_offset(tree: &[(String, Option<usize>)], selected: usize, body: usize) -> usize {
    let at = tree.iter().position(|t| t.1 == Some(selected)).unwrap_or(0);
    at.saturating_sub(body.saturating_sub(1))
}

/// The scroll's lines: each file's header, then its lines unless folded,
/// and a blank line (`GAP`, counted with the file above) between files.
fn layout(files: &[File], shown: &[Vec<Shown>], folded: &HashSet<String>) -> Vec<At> {
    let mut at = Vec::new();
    for (f, file) in files.iter().enumerate() {
        if f > 0 {
            at.push((f - 1, Some(GAP)));
        }
        at.push((f, None));
        if !folded.contains(&file.path) {
            at.extend((0..shown.get(f).map_or(0, Vec::len)).map(|i| (f, Some(i))));
        }
    }
    at
}

/// The diff row a line of the scroll is, if not a header or a gap.
fn row_at(shown: &[Vec<Shown>], at: At) -> Option<&Row> {
    Some(&shown.get(at.0)?.get(at.1?)?.row)
}

/// `scroll` moved, if need be, so the line at `cursor` shows: below the
/// sticky header, unless it is a header itself.
fn follow(at: &[At], cursor: usize, scroll: usize, body: usize) -> usize {
    let header = at.get(cursor).is_some_and(|a| a.1.is_none());
    let top = if header {
        cursor
    } else {
        cursor.saturating_sub(1)
    };
    if top < scroll {
        top
    } else if cursor >= scroll + body {
        cursor + 1 - body
    } else {
        scroll
    }
}

/// `cursor` pulled into the lines shown from `scroll`, below the sticky
/// header.
fn into_view(at: &[At], cursor: usize, scroll: usize, body: usize) -> usize {
    let first = scroll + usize::from(at.get(scroll).is_some_and(|a| a.1.is_some()));
    let end = (scroll + body).saturating_sub(1).max(first);
    cursor.clamp(first, end).min(at.len().saturating_sub(1))
}

/// `s` cut to its last `n` columns, an ellipsis in front when cut.
fn tail(s: &str, n: usize) -> String {
    if cols(s) <= n {
        return s.to_string();
    }
    let mut kept = Vec::new();
    let mut used = 0;
    for c in s.chars().rev() {
        let w = cols(&c.to_string());
        if used + w + 1 > n {
            break;
        }
        used += w;
        kept.push(c);
    }
    format!("…{}", kept.into_iter().rev().collect::<String>())
}

/// Columns `s` takes on screen, its colour codes taking none.
fn visible_cols(s: &str) -> usize {
    let mut plain = String::new();
    let mut rest = s;
    while let Some(at) = rest.find("\x1b[") {
        plain += &rest[..at];
        rest = rest[at..].find('m').map_or("", |end| &rest[at + end + 1..]);
    }
    cols(&(plain + rest))
}

/// Key hints: each key bright, what it does dim; as many as fit `width`,
/// `q` kept last.
fn hints(keys: &[(&str, &str)], width: usize) -> String {
    let quit = format!("q {DIM}quit{RESET}");
    let mut out = String::new();
    let mut used = 6;
    for (key, what) in keys {
        let w = cols(key) + cols(what) + 4;
        if used + w > width {
            break;
        }
        used += w;
        out += &format!("{key} {DIM}{what}{RESET}   ");
    }
    out + &quit
}

/// What the pane draws.
#[derive(Clone, Copy)]
struct View<'a> {
    files: &'a [File],
    shown: &'a [Vec<Shown>],
    at: &'a [At],
    folded: &'a HashSet<String>,
    cursor: usize,
    scroll: usize,
    focus: Focus,
    tree_shown: bool,
    rows: usize,
    width: usize,
}

/// Draws the header, the scroll of files beside the sidebar of their tree,
/// and `bottom`: the key hints, a note, or a comment being written.
fn draw(title: &str, tree: &[(String, Option<usize>)], bottom: &str, view: View) {
    let out = frame(title, tree, bottom, view);
    let mut stdout = io::stdout();
    // One synchronized update (DEC mode 2026): terminals that know it show
    // the frame whole, never half drawn.
    let _ = stdout.write_all(format!("\x1b[?2026h{out}\x1b[?2026l").as_bytes());
    let _ = stdout.flush();
}

/// What `draw` writes: every row, each placed and cleared.
fn frame(title: &str, tree: &[(String, Option<usize>)], bottom: &str, view: View) -> String {
    let View {
        files,
        shown,
        at,
        folded,
        cursor,
        scroll,
        focus,
        tree_shown,
        rows,
        width,
    } = view;
    let dw = diff_width(width, tree_shown);
    let body = rows.saturating_sub(2);
    let (added, removed) = files
        .iter()
        .fold((0, 0), |(a, r), f| (a + f.added, r + f.removed));
    let stats = format!("{} changed  +{added} −{removed} ", files.len());
    let gap = width.saturating_sub(visible_cols(title) + cols(&stats) + 2);
    let mut lines = vec![format!(
        " {BOLD}{title}{RESET}{}{DIM}{} changed{RESET}  {GREEN}+{added}{RESET} {RED}−{removed}{RESET}",
        " ".repeat(gap),
        files.len()
    )];
    let digits = shown
        .iter()
        .flatten()
        .map(|r| r.row.old.max(r.row.new))
        .max()
        .unwrap_or(0)
        .to_string()
        .len()
        .max(3);
    let selected = at.get(cursor).map_or(0, |a| a.0);
    // The sidebar: a title row, then the tree.
    let offset = list_offset(tree, selected, body.saturating_sub(1));
    // The top line's file keeps its header in view, over that line.
    let sticky = at.get(scroll).filter(|a| a.1.is_some()).map(|a| a.0);
    let text_width = if tree_shown { dw.saturating_sub(1) } else { dw };
    // The sidebar runs from the diff's last column to the edge, a column of
    // margin each side, and down as far as the tree.
    let inner = (width + 1).saturating_sub(dw + 2);
    for i in 0..body {
        let on_cursor = focus == Focus::Diff && scroll + i == cursor;
        let header = |f: usize, on_cursor| {
            header_row(
                &files[f],
                folded.contains(&files[f].path),
                on_cursor,
                text_width,
            )
        };
        let left = match (sticky, at.get(scroll + i)) {
            (Some(f), _) if i == 0 => header(f, false),
            (_, Some(&(f, None))) => header(f, on_cursor),
            (_, Some(&(f, Some(j)))) => shown[f]
                .get(j)
                .map(|line| diff_row(line, digits, text_width, on_cursor))
                .unwrap_or_default(),
            _ if i == 0 && files.is_empty() => format!(" {DIM}no changes{RESET}"),
            _ => String::new(),
        };
        if !tree_shown {
            lines.push(left);
            continue;
        }
        let right = match i.checked_sub(1).map(|t| tree.get(offset + t)) {
            None => {
                let label = format!(
                    "{BOLD}Files{RESET}{SIDEBAR}  {DIM}{}{RESET}{SIDEBAR}",
                    files.len()
                );
                let used = 7 + files.len().to_string().len();
                format!("{label}{}", " ".repeat(inner.saturating_sub(used)))
            }
            Some(Some((dir, None))) => {
                let dir = cut(dir, inner.saturating_sub(2));
                let pad = " ".repeat(inner.saturating_sub(cols(&dir) + 2));
                format!("{DIM}▾ {dir}{RESET}{SIDEBAR}{pad}")
            }
            Some(Some((_, Some(f)))) => {
                let bg = match (*f == selected, focus) {
                    (true, Focus::Files) => HEADER_CURSOR,
                    (true, Focus::Diff) => SELECTED,
                    _ => SIDEBAR,
                };
                tree_row(&files[*f], bg, inner)
            }
            // A row of margin closes the sidebar; below it, nothing: it is
            // as tall as the files it lists.
            Some(None) if i == tree.len().saturating_sub(offset) + 1 => " ".repeat(inner),
            Some(None) => {
                lines.push(left);
                continue;
            }
        };
        lines.push(format!(
            "{left}\x1b[{row};{dw}H{SIDEBAR} {right}{SIDEBAR} {RESET}",
            row = i + 2
        ));
    }
    lines.push(bottom.to_string());

    let mut out = String::from("\x1b[?7l");
    for (i, line) in lines.iter().enumerate() {
        out += &format!("\x1b[{};1H\x1b[K{line}", i + 1);
    }
    out
}

/// A file's header in the scroll, `width` columns on a bar, brighter under
/// the cursor: fold arrow, status, path (its end kept), counts.
fn header_row(file: &File, folded: bool, on_cursor: bool, width: usize) -> String {
    let bg = if on_cursor { HEADER_CURSOR } else { SELECTED };
    let arrow = if folded { "▸" } else { "▾" };
    let counts = cols(&format!("+{} −{}", file.added, file.removed));
    let path = tail(&file.path, width.saturating_sub(counts + 7));
    let gap = " ".repeat(width.saturating_sub(cols(&path) + counts + 6));
    format!(
        "{bg} {DIM}{arrow}{RESET}{bg} {}{}{RESET}{bg} {BOLD}{path}{RESET}{bg}{gap}{GREEN}+{}{RESET}{bg} {RED}−{}{RESET}{bg} {RESET}",
        status_colour(file.status),
        file.status,
        file.added,
        file.removed
    )
}

/// One diff line, `width` columns wide: changed lines get a bar and a tint,
/// every line its number, and the cursor's line a brighter tint.
fn diff_row(shown: &Shown, digits: usize, width: usize, on_cursor: bool) -> String {
    let row = &shown.row;
    let text_cols = width.saturating_sub(digits + 3);
    let (bar, bg) = match (row.kind, on_cursor) {
        (Kind::Added, false) => (format!("{GREEN}▌"), ADDED_BG),
        (Kind::Added, true) => (format!("{GREEN}▌"), ADDED_CURSOR),
        (Kind::Removed, false) => (format!("{RED}▌"), REMOVED_BG),
        (Kind::Removed, true) => (format!("{RED}▌"), REMOVED_CURSOR),
        (_, false) => (" ".to_string(), ""),
        (_, true) => (" ".to_string(), CURSOR),
    };
    if row.kind == Kind::Hunk {
        // The lines between hunks, as a faint band across.
        let bg = if on_cursor { CURSOR } else { HUNK_BG };
        let label = format!(
            "{} unmodified line{}",
            row.new,
            if row.new == 1 { "" } else { "s" }
        );
        let pad = " ".repeat(width.saturating_sub(digits + 4 + cols(&label)));
        return format!("{bg}{DIM}{}⋯   {label}{pad}{RESET}", " ".repeat(digits));
    }
    let n = if row.kind == Kind::Removed {
        row.old
    } else {
        row.new
    };
    let number = if on_cursor { "" } else { DIM };
    let (text, used) = paint(&shown.spans, text_cols, bg);
    let pad = " ".repeat(text_cols.saturating_sub(used));
    format!("{bar}{RESET}{bg}{number}{n:>digits$}{RESET}{bg}  {text}{bg}{pad}{RESET}")
}

/// A file's status letter's colour.
fn status_colour(status: char) -> &'static str {
    match status {
        'A' => GREEN,
        'D' => RED,
        'R' => CYAN,
        _ => YELLOW,
    }
}

/// A file in the tree, `width` columns wide on `bg`: status, name, counts.
fn tree_row(file: &File, bg: &str, width: usize) -> String {
    let colour = status_colour(file.status);
    let name = file.path.rsplit('/').next().unwrap_or(&file.path);
    let indent = if file.path.contains('/') { "  " } else { "" };
    let counts = format!("+{} −{}", file.added, file.removed);
    let room = width.saturating_sub(cols(indent) + cols(&counts) + 4);
    // A long name keeps its end, as reviewr does.
    let name = if cols(name) > room {
        let tail: Vec<char> = name.chars().rev().take(room.saturating_sub(1)).collect();
        format!("…{}", tail.into_iter().rev().collect::<String>())
    } else {
        name.to_string()
    };
    let gap = width.saturating_sub(cols(indent) + cols(&name) + cols(&counts) + 3);
    format!(
        "{bg}{indent}{colour}{}{RESET}{bg} {name}{}{GREEN}+{}{RESET}{bg} {RED}−{}{RESET}{bg} ",
        file.status,
        " ".repeat(gap),
        file.added,
        file.removed
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_paths_and_control_characters() {
        let diff = "diff --git \"a/caf\\303\\251.txt\" \"b/caf\\303\\251.txt\"\n\
                    --- \"a/caf\\303\\251.txt\"\n+++ \"b/caf\\303\\251.txt\"\n\
                    @@ -1 +1 @@\n-a\n+b\u{1b}]52;c;x\u{7}\n";
        let files = parse(diff);
        assert_eq!(files[0].path, "café.txt");
        assert_eq!(files[0].rows[2].text, "b\u{fffd}]52;c;x\u{fffd}");
    }

    #[test]
    fn tsv_keeps_its_tabs_to_split_columns() {
        let diff =
            "diff --git a/t.tsv b/t.tsv\n--- a/t.tsv\n+++ b/t.tsv\n@@ -1 +1 @@\n-a\tb\n+a\tc\n";
        let lines = diff_lines(&parse(diff)[0], true);
        let texts: Vec<&str> = lines[1].spans.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(texts, ["a", "\t", "c"]);
        assert_eq!(paint(&lines[1].spans, 20, "").1, 2 + TAB_COLS);
    }

    #[test]
    fn languages_beyond_syntects_own_are_highlighted() {
        let (syntaxes, _) = highlighting();
        for ext in ["ts", "tsx", "kt", "nix", "toml", "swift", "Dockerfile"] {
            assert!(syntaxes.find_syntax_by_extension(ext).is_some(), "{ext}");
        }
    }

    #[test]
    fn a_saved_pr_diff_opens_as_it_was_and_old_ones_go() {
        let dir = tempfile::TempDir::new().unwrap();
        let stale = dir.path().join("o-r-pull-1.json");
        std::fs::write(&stale, "{}").unwrap();
        let week_ago = SystemTime::now() - SAVED_FOR - Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(week_ago)
            .unwrap();
        let path = saved_path(dir.path(), "https://github.com/o/r/pull/7");
        assert!(path.ends_with("o-r-pull-7.json"));
        let diff = "diff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -1 +1 @@\n-x\n+y\n\
                    diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-x\n+y\n";
        save(&path, "main → topic", diff);
        assert_eq!(
            load_saved(&path),
            Some(("main → topic".into(), files(diff)))
        );
        assert!(!stale.exists());
    }

    #[test]
    fn columns_colour_each_field_and_keep_quoted_commas() {
        let runs = columns("a,\"b,c\",d", ',');
        let texts: Vec<&str> = runs.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(texts, ["a", ",", "\"b,c\"", ",", "d"]);
        assert_ne!(runs[0].0, runs[2].0);
    }

    #[test]
    fn narrow_panes_draw_and_drop_the_tree() {
        let files =
            files("diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-x\n+y\n");
        let shown: Vec<_> = files.iter().map(|f| diff_lines(f, false)).collect();
        let at = layout(&files, &shown, &HashSet::new());
        let folded = HashSet::new();
        for width in [0, 1, 8, 12, 20, 23, 24, 30, 59, 60, 120] {
            for tree_shown in [true, false] {
                let view = View {
                    files: &files,
                    shown: &shown,
                    at: &at,
                    folded: &folded,
                    cursor: 0,
                    scroll: 0,
                    focus: Focus::Diff,
                    tree_shown,
                    rows: 10,
                    width,
                };
                // Used to panic (capacity overflow) with the tree at 20 columns or fewer.
                frame("t", &tree(&files), "", view);
            }
        }
        assert!(!tree_on(true, TREE_MIN - 1));
        assert!(tree_on(true, TREE_MIN));
        assert!(!tree_on(false, 200));
    }

    #[test]
    fn every_file_in_one_scroll_and_a_folded_one_is_its_header() {
        let diff = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-x\n+y\n\
                    diff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -3 +3 @@\n-x\n+y\n";
        let files = files(diff);
        let shown: Vec<_> = files.iter().map(|f| diff_lines(f, false)).collect();
        let at = layout(&files, &shown, &HashSet::new());
        // A blank line between the files; b.rs starts at line 3, so a
        // band for the lines above its first hunk.
        assert_eq!(
            at,
            [
                (0, None),
                (0, Some(0)),
                (0, Some(1)),
                (0, Some(GAP)),
                (1, None),
                (1, Some(0)),
                (1, Some(1)),
                (1, Some(2))
            ]
        );
        let folded = HashSet::from(["a.rs".to_string()]);
        let at = layout(&files, &shown, &folded);
        assert_eq!(at[..3], [(0, None), (0, Some(GAP)), (1, None)]);
        assert_eq!(row_at(&shown, at[3]).map(|r| r.kind), Some(Kind::Hunk));
        assert_eq!(row_at(&shown, at[0]), None);
        assert_eq!(row_at(&shown, at[1]), None);
    }

    #[test]
    fn the_cursor_stays_below_the_sticky_header() {
        // A header, then twenty lines of its file.
        let at: Vec<At> = std::iter::once((0, None))
            .chain((0..20).map(|i| (0, Some(i))))
            .collect();
        // Moving up to line 5 from below shows its header-less line above it.
        assert_eq!(follow(&at, 5, 8, 10), 4);
        // On the header itself, the header is the top.
        assert_eq!(follow(&at, 0, 3, 10), 0);
        // Moving down past the end of the screen.
        assert_eq!(follow(&at, 15, 0, 10), 6);
        assert_eq!(follow(&at, 7, 3, 10), 3);
        // The wheel scrolled past the cursor: it comes along, under the
        // sticky header's row.
        assert_eq!(into_view(&at, 2, 5, 10), 6);
        assert_eq!(into_view(&at, 19, 5, 10), 14);
    }

    #[test]
    fn a_comment_names_the_line_it_is_on() {
        let row = |kind, old, new| Row {
            kind,
            old,
            new,
            text: String::new(),
        };
        assert_eq!(place("a.rs", Some(&row(Kind::Added, 0, 12))), "a.rs:12");
        assert_eq!(place("a.rs", Some(&row(Kind::Context, 9, 12))), "a.rs:12");
        assert_eq!(
            place("a.rs", Some(&row(Kind::Removed, 7, 0))),
            "a.rs:7 (removed)"
        );
        assert_eq!(place("a.rs", Some(&row(Kind::Hunk, 0, 4))), "a.rs");
        assert_eq!(place("a.rs", None), "a.rs");
        assert_eq!(
            comment_text("a.rs:12", "이름 바꿔줘"),
            "a.rs:12 — 이름 바꿔줘 "
        );
        assert_eq!(tail("src/long/path.rs", 8), "…path.rs");
        assert_eq!(visible_cols(&format!("main {DIM}· 한글{RESET}")), 11);
    }

    #[test]
    fn parse_numbers_lines_and_reads_status() {
        let diff = "diff --git a/a.rs b/a.rs\nindex 1..2 100644\n--- a/a.rs\n+++ b/a.rs\n\
                    @@ -10,3 +10,3 @@ fn main() {\n ctx\n-old\n+new\n+more\n\
                    diff --git a/b.md b/b.md\nnew file mode 100644\n--- /dev/null\n+++ b/b.md\n\
                    @@ -0,0 +1 @@\n+hi\n";
        let files = parse(diff);
        assert_eq!(files.len(), 2);
        let a = &files[0];
        assert_eq!(
            (a.path.as_str(), a.status, a.added, a.removed),
            ("a.rs", 'M', 2, 1)
        );
        let row = |kind, old, new, text: &str| Row {
            kind,
            old,
            new,
            text: text.into(),
        };
        assert_eq!(
            a.rows,
            vec![
                row(Kind::Hunk, 10, 10, "fn main() {"),
                row(Kind::Context, 10, 10, "ctx"),
                row(Kind::Removed, 11, 0, "old"),
                row(Kind::Added, 0, 11, "new"),
                row(Kind::Added, 0, 12, "more"),
            ]
        );
        assert_eq!((files[1].path.as_str(), files[1].status), ("b.md", 'A'));
    }
}
