//! A session's background tasks, for the Herdr app's Session Rails panel.
//!
//! Claude Code: background Bash commands and background subagents. A
//! `tool_use` with `run_in_background` starts one (an `Agent` result with
//! `"status":"async_launched"` too), its result names the task id
//! (`backgroundTaskId` or `agentId`), and a `<task-notification>` with that id
//! ends it.
//!
//! Codex: subagents (`SubAgentActivity` started and completed) and commands
//! that outlived their first wait (an `exec` output with a `session_id`, ended
//! by the `CommandExecution` of that process, or by its command session
//! leaving `world_state` when it is interrupted). Both show as subagents.
//!
//! Transcripts grow to tens of MB, so each file is read once: the offset and
//! the tasks found so far are kept in a state file between runs.

use std::collections::HashMap;
use std::fs::{self, File};
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use crate::{message_time, object, parse, read_appended, session_files};

/// One background task.
#[derive(Clone)]
pub struct Task {
    /// The id its end is reported by (Claude's task id, a Codex thread or process).
    pub id: String,
    /// `bash` (a Claude Code background command: it has an output file) or `agent`.
    pub kind: String,
    pub title: String,
    /// When it started (Unix seconds).
    pub started: u64,
    /// `None` while it runs; how it ended (`completed`, `failed`, `killed`...).
    pub status: Option<String>,
    /// A Claude Code background command's output file.
    pub output: Option<String>,
}

impl Task {
    fn running(id: String, kind: &str, title: &str, started: u64) -> Self {
        Self {
            id,
            kind: kind.into(),
            title: title.into(),
            started,
            status: None,
            output: None,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id, "kind": self.kind, "title": self.title, "started": self.started,
            "status": self.status, "output": self.output,
        })
    }

    fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            id: v["id"].as_str()?.to_string(),
            kind: v["kind"].as_str()?.to_string(),
            title: v["title"].as_str()?.to_string(),
            started: v["started"].as_u64()?,
            status: v["status"].as_str().map(String::from),
            output: v["output"].as_str().map(String::from),
        })
    }
}

/// How far one file has been read, and what was found.
#[derive(Default)]
struct Scan {
    offset: u64,
    tasks: Vec<Task>,
    /// A started task's index by the call that started it, until its id is known.
    calls: HashMap<String, usize>,
    /// Codex: the command each `exec` call ran, until its output comes.
    commands: HashMap<String, String>,
}

impl Scan {
    /// Marks the task `id` ended with `status`.
    fn finish(&mut self, id: &str, status: &str) {
        if let Some(task) = self.tasks.iter_mut().find(|t| t.id == id) {
            task.status = Some(status.to_string());
        }
    }
}

/// A transcript untouched this long is dropped from the state file.
const KEEP: Duration = Duration::from_secs(7 * 86400);

/// Every file's [`Scan`], kept in one state file.
#[derive(Default)]
pub struct TaskState {
    files: HashMap<String, Scan>,
    /// Something changed since `load`: `save` writes only then.
    dirty: bool,
    /// The files this run read: `save` writes only theirs over what is on disk.
    touched: Vec<String>,
}

impl TaskState {
    pub fn load(path: &Path) -> Self {
        let Some(v) = fs::read_to_string(path).ok().and_then(|s| parse(&s)) else {
            return Self::default();
        };
        let files = object(&v)
            .filter_map(|(file, v)| {
                let scan = Scan {
                    offset: v["offset"].as_u64()?,
                    tasks: v["tasks"]
                        .as_array()?
                        .iter()
                        .filter_map(Task::from_json)
                        .collect(),
                    calls: serde_json::from_value(v["calls"].clone()).unwrap_or_default(),
                    commands: serde_json::from_value(v["commands"].clone()).unwrap_or_default(),
                };
                Some((file.clone(), scan))
            })
            .collect();
        let mut state = Self {
            files,
            ..Self::default()
        };
        // Transcripts gone or long untouched: their sessions won't be asked about again.
        let now = SystemTime::now();
        state.files.retain(|file, _| {
            fs::metadata(file)
                .and_then(|m| m.modified())
                .is_ok_and(|t| now.duration_since(t).unwrap_or_default() < KEEP)
        });
        state.dirty = state.files.len() != object(&v).count();
        state
    }

    /// Writes what changed. Another run (another tab's rails) may have saved since
    /// `load`: its files are taken from disk again, so neither undoes the other.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let disk = Self::load(path).files;
        let fresh = |file: &String| !self.touched.contains(file);
        let v: serde_json::Map<String, Value> = disk
            .iter()
            .filter(|(file, _)| fresh(file))
            .chain(self.files.iter().filter(|(file, _)| !fresh(file)))
            .map(|(file, s)| {
                let v = json!({
                    "offset": s.offset,
                    "tasks": s.tasks.iter().map(Task::to_json).collect::<Vec<_>>(),
                    "calls": s.calls,
                    "commands": s.commands,
                });
                (file.clone(), v)
            })
            .collect();
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        fs::write(&tmp, Value::Object(v).to_string())?;
        fs::rename(&tmp, path)
    }

    /// Reads `path` past where it was last read, feeding each complete line to `f`.
    fn read(&mut self, path: &Path, f: fn(&mut Scan, &str)) -> &mut Scan {
        let key = path.display().to_string();
        if !self.touched.contains(&key) {
            self.touched.push(key.clone());
        }
        let scan = self.files.entry(key).or_default();
        let Ok(file) = File::open(path) else {
            return scan;
        };
        // A file that shrank was rewritten: read it again from the start.
        if file.metadata().map_or(0, |m| m.len()) < scan.offset {
            *scan = Scan::default();
            self.dirty = true;
        }
        let mut offset = scan.offset;
        read_appended(file, &mut offset, |line| f(scan, line.trim_end()));
        if offset != scan.offset {
            scan.offset = offset;
            self.dirty = true;
        }
        scan
    }
}

/// The text between `<tag>` and `</tag>` in a line.
fn tag<'a>(line: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let start = line.find(&open)? + open.len();
    let end = start + line[start..].find(&format!("</{tag}>"))?;
    Some(&line[start..end])
}

/// A session's background tasks, oldest first: `kind` is `claude` or `codex`.
pub fn tasks(home: &Path, kind: &str, session_id: &str, state: &mut TaskState) -> Vec<Task> {
    let mut tasks = Vec::new();
    for path in session_files(home, kind, session_id) {
        if kind == "codex" {
            tasks.extend(state.read(&path, codex_line).tasks.iter().cloned());
            continue;
        }
        let scan = state.read(&path, claude_line);
        // A running command's output file, from where Claude Code keeps it; kept once found.
        let mut found = false;
        for task in scan
            .tasks
            .iter_mut()
            .filter(|t| t.kind == "bash" && t.output.is_none())
        {
            task.output = path
                .parent()
                .and_then(|p| output_file(p, session_id, &task.id));
            found |= task.output.is_some();
        }
        tasks.extend(scan.tasks.iter().cloned());
        state.dirty |= found;
    }
    tasks
}

fn claude_line(scan: &mut Scan, line: &str) {
    // Only the record that delivers them: a tool result may quote the markup.
    if line.contains("<task-notification>") {
        let Some(v) = parse(line) else { return };
        // One record may carry several (queued while Claude was busy).
        for note in notices(&v)
            .iter()
            .flat_map(|text| text.split("<task-notification>").skip(1))
        {
            let Some(id) = tag(note, "task-id") else {
                continue;
            };
            let output = tag(note, "output-file").map(String::from);
            // A subagent reports each time it stops: the last word stands.
            scan.finish(id, tag(note, "status").unwrap_or("completed"));
            if let Some(task) = scan
                .tasks
                .iter_mut()
                .find(|t| t.id == id && t.kind == "bash")
            {
                task.output = output.or(task.output.take());
            }
        }
        return;
    }
    // A task stopped with TaskStop: no notification follows, only this result.
    // Anything else quoting the phrase (a prompt, a command) goes on below.
    if line.contains("Successfully stopped task")
        && let Some(v) = parse(line)
        && v["type"] == "user"
        && v["toolUseResult"]["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("Successfully stopped task"))
        && let Some(id) = v["toolUseResult"]["task_id"].as_str()
    {
        scan.finish(id, "killed");
        return;
    }
    let started =
        line.contains(r#""run_in_background":true"#) && line.contains(r#""type":"assistant""#);
    // A result for a call started in the background, or an agent that went there on its own.
    let answered = scan.calls.keys().any(|call| line.contains(call.as_str()));
    if !started && !answered && !line.contains(r#""async_launched""#) {
        return;
    }
    let Some(v) = parse(line) else { return };
    let at = message_time(line).unwrap_or(0);
    if started {
        for call in v["message"]["content"].as_array().into_iter().flatten() {
            let input = &call["input"];
            if call["type"] != "tool_use" || input["run_in_background"] != true {
                continue;
            }
            let Some(call_id) = call["id"].as_str() else {
                continue;
            };
            let bash = call["name"] == "Bash";
            let title = input["description"]
                .as_str()
                .filter(|d| !d.is_empty())
                .or_else(|| input["command"].as_str().and_then(|c| c.lines().next()))
                .unwrap_or(if bash { "Background command" } else { "Agent" });
            scan.calls.insert(call_id.to_string(), scan.tasks.len());
            let kind = if bash { "bash" } else { "agent" };
            // Its own id until the result names the task.
            scan.tasks
                .push(Task::running(format!("call:{call_id}"), kind, title, at));
        }
        return;
    }
    let result = &v["toolUseResult"];
    let Some(call_id) = v["message"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|c| c["tool_use_id"].as_str())
    else {
        return;
    };
    // Only a launch names a task: a foreground agent's result has an `agentId` too.
    let id = result["backgroundTaskId"].as_str().or_else(|| {
        (result["status"] == "async_launched")
            .then(|| result["agentId"].as_str())
            .flatten()
    });
    let index = match scan.calls.remove(call_id) {
        Some(index) => index,
        None if id.is_some() => {
            let title = result["description"].as_str().unwrap_or("Agent");
            scan.tasks
                .push(Task::running(format!("call:{call_id}"), "agent", title, at));
            scan.tasks.len() - 1
        }
        None => return,
    };
    let Some(task) = scan.tasks.get_mut(index) else {
        return;
    };
    match id {
        Some(id) => {
            task.id = id.to_string();
            task.output = result["backgroundOutputPath"].as_str().map(String::from);
        }
        // Denied, interrupted or failed before it started: it never ran.
        None => task.status = Some("failed".into()),
    }
}

/// The texts a record delivers notifications in: a queued message's
/// `content`, or the user message itself, never a tool result.
fn notices(v: &Value) -> Vec<&str> {
    match v["type"].as_str() {
        Some("queue-operation") => v["content"].as_str().into_iter().collect(),
        Some("user") => match &v["message"]["content"] {
            Value::String(text) => vec![text],
            content => content
                .as_array()
                .into_iter()
                .flatten()
                .filter(|part| part["type"] == "text")
                .filter_map(|part| part["text"].as_str())
                .collect(),
        },
        _ => Vec::new(),
    }
}

/// `<tmp>/claude-<uid>/<project>/<session>/tasks/<id>.output`, if it is there.
fn output_file(project: &Path, session_id: &str, id: &str) -> Option<String> {
    if id.starts_with("call:") {
        return None;
    }
    let project = project.file_name()?;
    // macOS's /tmp is a link to /private/tmp: look once.
    let tmp = if Path::new("/private/tmp").is_dir() {
        "/private/tmp"
    } else {
        "/tmp"
    };
    fs::read_dir(tmp)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("claude-"))
        .map(|e| {
            e.path()
                .join(project)
                .join(session_id)
                .join("tasks")
                .join(format!("{id}.output"))
        })
        .find(|p| p.exists())
        .map(|p| p.display().to_string())
}

fn codex_line(scan: &mut Scan, line: &str) {
    // A started command's output names its call; nothing else here needs parsing.
    let relevant = [
        "SubAgentActivity",
        "exec_command",
        "CommandExecution",
        "command_sessions",
    ];
    if !relevant.iter().any(|k| line.contains(k))
        && !scan
            .commands
            .keys()
            .any(|call| line.contains(call.as_str()))
    {
        return;
    }
    let Some(v) = parse(line) else { return };
    let p = &v["payload"];
    // A command session dropped (`null`) or no longer running: interrupted or
    // stopped, its process ended without a CommandExecution.
    if v["type"] == "world_state" {
        let sessions = p["state"]["command_sessions"]["sessions"].as_object();
        for (process, session) in sessions.into_iter().flatten() {
            let id = format!("process:{process}");
            let ended = match session {
                Value::Null => "killed",
                s if s["status"] != "Running" => "completed",
                _ => continue,
            };
            if let Some(task) = scan
                .tasks
                .iter_mut()
                .find(|t| t.id == id && t.status.is_none())
            {
                task.status = Some(ended.into());
            }
        }
        return;
    }
    let at = message_time(line).unwrap_or(0);
    match p["type"].as_str() {
        // A command: through code mode's `exec` script, or `exec_command` called directly.
        Some("custom_tool_call") => {
            if let (Some(call), Some(cmd)) =
                (p["call_id"].as_str(), p["input"].as_str().and_then(js_cmd))
            {
                scan.commands.insert(call.to_string(), cmd);
            }
        }
        Some("function_call") if p["name"] == "exec_command" => {
            let args = p["arguments"].as_str().and_then(parse);
            if let (Some(call), Some(cmd)) = (
                p["call_id"].as_str(),
                args.as_ref().and_then(|a| a["cmd"].as_str()),
            ) {
                scan.commands
                    .insert(call.to_string(), cmd.replace('\n', " "));
            }
        }
        // Its output: still running after the first wait, its process is a task.
        // Either way the call is answered.
        Some("custom_tool_call_output" | "function_call_output") => {
            let call = p["call_id"].as_str().unwrap_or_default();
            let Some(command) = scan.commands.remove(call) else {
                return;
            };
            let Some(process) = running_process(&p["output"]) else {
                return;
            };
            let id = format!("process:{process}");
            if !scan.tasks.iter().any(|t| t.id == id) {
                scan.tasks.push(Task::running(id, "agent", &command, at));
            }
        }
        Some("item_completed") => {
            let item = &p["item"];
            match item["type"].as_str() {
                Some("SubAgentActivity") => {
                    let Some(thread) = item["agent_thread_id"].as_str() else {
                        return;
                    };
                    let id = format!("thread:{thread}");
                    if item["kind"] == "started" {
                        let path = item["agent_path"].as_str().unwrap_or("agent");
                        let title = path.rsplit('/').next().unwrap_or(path);
                        scan.tasks.push(Task::running(id, "agent", title, at));
                    } else {
                        scan.finish(&id, item["kind"].as_str().unwrap_or("completed"));
                    }
                }
                Some("CommandExecution") => {
                    let id = format!(
                        "process:{}",
                        item["process_id"].as_str().unwrap_or_default()
                    );
                    scan.finish(&id, item["status"].as_str().unwrap_or("completed"));
                }
                _ => {}
            }
        }
        _ => {}
    }
}

/// The process a command's output says is still running: a `session_id` in
/// its JSON, or "session ID <n>" in its text.
fn running_process(output: &Value) -> Option<u64> {
    let texts: Vec<&str> = match output {
        Value::String(text) => vec![text],
        _ => output
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| part["text"].as_str())
            .collect(),
    };
    texts.iter().find_map(|text| {
        if let Some(id) = parse(text).and_then(|v| v["session_id"].as_u64()) {
            return Some(id);
        }
        let rest = &text[text.find("session ID ")? + "session ID ".len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    })
}

/// The `cmd:"..."` an `exec` call's script passed to `tools.exec_command`.
fn js_cmd(script: &str) -> Option<String> {
    let start = script.find("exec_command(")?;
    let rest = &script[start..];
    let at = rest.find("cmd:\"")? + 5;
    let mut out = String::new();
    let mut chars = rest[at..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push(' '),
                c => out.push(c),
            },
            c => out.push(c),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(lines: &[&str], f: fn(&mut Scan, &str)) -> Vec<Task> {
        let mut scan = Scan::default();
        for line in lines {
            f(&mut scan, line);
        }
        scan.tasks
    }

    #[test]
    fn claude_background_command_starts_and_ends() {
        let tasks = feed(
            &[
                r#"{"type":"assistant","timestamp":"2026-08-26T04:55:28.683Z","message":{"content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"sleep 9\necho","description":"Rebuild alpha","run_in_background":true}}]}}"#,
                r#"{"type":"user","timestamp":"2026-08-26T04:55:28.798Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1"}]},"toolUseResult":{"backgroundTaskId":"bb1"}}"#,
            ],
            claude_line,
        );
        assert_eq!(tasks.len(), 1);
        assert_eq!(
            (
                tasks[0].id.as_str(),
                tasks[0].kind.as_str(),
                tasks[0].title.as_str()
            ),
            ("bb1", "bash", "Rebuild alpha")
        );
        assert_eq!(tasks[0].status, None);

        let mut scan = Scan {
            tasks,
            ..Scan::default()
        };
        claude_line(
            &mut scan,
            r#"{"type":"queue-operation","content":"<task-notification>\n<task-id>bb1</task-id>\n<output-file>/tmp/x/bb1.output</output-file>\n<status>completed</status>"}"#,
        );
        assert_eq!(scan.tasks[0].status.as_deref(), Some("completed"));
        assert_eq!(scan.tasks[0].output.as_deref(), Some("/tmp/x/bb1.output"));
    }

    #[test]
    fn claude_task_stopped_with_task_stop_ends() {
        let tasks = feed(
            &[
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"python3 -m http.server","run_in_background":true}}]}}"#,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1"}]},"toolUseResult":{"backgroundTaskId":"bb1"}}"#,
                // The request log quotes it too: only the user record counts.
                r#"{"type":"api-request-blob","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_2"}]},"toolUseResult":{"message":"Successfully stopped task: bb1","task_id":"bb1"}}"#,
            ],
            claude_line,
        );
        assert_eq!(tasks[0].status, None);

        let mut scan = Scan {
            tasks,
            ..Scan::default()
        };
        claude_line(
            &mut scan,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_2"}]},"toolUseResult":{"message":"Successfully stopped task: bb1 (python3 -m http.server)","task_id":"bb1","task_type":"local_bash"}}"#,
        );
        assert_eq!(scan.tasks[0].status.as_deref(), Some("killed"));
    }

    #[test]
    fn claude_task_quoting_the_stop_phrase_still_starts() {
        let tasks = feed(
            &[
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"rg 'Successfully stopped task' ~/.claude","run_in_background":true}}]}}"#,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1"}]},"toolUseResult":{"backgroundTaskId":"bb1"}}"#,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_9"}]},"toolUseResult":{"status":"async_launched","agentId":"a01","description":"review","prompt":"Successfully stopped task"}}"#,
            ],
            claude_line,
        );
        let ids: Vec<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["bb1", "a01"]);
    }

    #[test]
    fn claude_async_agent_without_flag_is_a_task() {
        let tasks = feed(
            &[
                r#"{"type":"user","timestamp":"2026-09-09T02:59:38.512Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_9"}]},"toolUseResult":{"isAsync":true,"status":"async_launched","agentId":"a01","description":"explore"}}"#,
            ],
            claude_line,
        );
        assert_eq!(
            (
                tasks[0].id.as_str(),
                tasks[0].kind.as_str(),
                tasks[0].title.as_str()
            ),
            ("a01", "agent", "explore")
        );
    }

    #[test]
    fn codex_subagent_and_long_command() {
        let tasks = feed(
            &[
                r#"{"timestamp":"2026-12-08T00:23:45.000Z","type":"response_item","payload":{"type":"custom_tool_call","call_id":"c1","name":"exec","input":"text(await tools.exec_command({cmd:\"sleep 25; echo slept\",yield_time_ms:1000}));"}}"#,
                r#"{"timestamp":"2026-12-08T00:23:47.000Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c1","output":[{"type":"input_text","text":"Script completed"},{"type":"input_text","text":"{\"session_id\":87583,\"output\":\"\"}"}]}}"#,
                r#"{"timestamp":"2026-12-08T00:23:49.000Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"SubAgentActivity","kind":"started","agent_thread_id":"t2","agent_path":"/root/hi"}}}"#,
                r#"{"timestamp":"2026-12-08T00:23:52.000Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"SubAgentActivity","kind":"completed","agent_thread_id":"t2","agent_path":"/root/hi"}}}"#,
            ],
            codex_line,
        );
        assert_eq!(tasks.len(), 2);
        assert_eq!(
            (tasks[0].title.as_str(), tasks[0].status.as_deref()),
            ("sleep 25; echo slept", None)
        );
        assert_eq!(
            (tasks[1].title.as_str(), tasks[1].status.as_deref()),
            ("hi", Some("completed"))
        );
        let mut scan = Scan {
            tasks,
            ..Scan::default()
        };
        codex_line(
            &mut scan,
            r#"{"timestamp":"2026-12-08T00:24:11.000Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"CommandExecution","process_id":"87583","status":"completed"}}}"#,
        );
        assert_eq!(scan.tasks[0].status.as_deref(), Some("completed"));
    }

    #[test]
    fn codex_command_dropped_from_command_sessions_ends() {
        let tasks = feed(
            &[
                r#"{"timestamp":"2026-12-08T00:23:45.000Z","type":"response_item","payload":{"type":"custom_tool_call","call_id":"c1","name":"exec","input":"text(await tools.exec_command({cmd:\"sleep 25\",yield_time_ms:1000}));"}}"#,
                r#"{"timestamp":"2026-12-08T00:23:49.576Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c1","output":[{"type":"input_text","text":"{\"session_id\":87583,\"output\":\"\"}"}]}}"#,
                r#"{"timestamp":"2026-12-08T00:23:49.576Z","type":"world_state","payload":{"full":false,"state":{"command_sessions":{"sessions":{"87583":{"session_id":87583,"status":"Running","in_use":false}},"omitted":0,"polling_unavailable":false}}}}"#,
            ],
            codex_line,
        );
        assert_eq!(tasks[0].status, None);
        let mut scan = Scan {
            tasks,
            ..Scan::default()
        };
        // Interrupted: the session is gone, and no CommandExecution follows.
        codex_line(
            &mut scan,
            r#"{"timestamp":"2026-12-08T00:23:51.599Z","type":"world_state","payload":{"full":false,"state":{"command_sessions":{"sessions":{"87583":null}}}}}"#,
        );
        assert_eq!(scan.tasks[0].status.as_deref(), Some("killed"));
    }

    #[test]
    fn state_resumes_and_writes_only_on_change() {
        let dir = std::env::temp_dir().join(format!("herdr-sim-tasks-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (log, state_path) = (dir.join("s.jsonl"), dir.join("state.json"));
        fs::write(&log, "{\"type\":\"event_msg\",\"payload\":{\"type\":\"item_completed\",\"item\":{\"type\":\"SubAgentActivity\",\"kind\":\"started\",\"agent_thread_id\":\"t1\",\"agent_path\":\"/root/a\"}}}\n").unwrap();

        let mut state = TaskState::load(&state_path);
        assert_eq!(state.read(&log, codex_line).tasks.len(), 1);
        state.save(&state_path).unwrap();

        let mut again = TaskState::load(&state_path);
        assert_eq!(
            again.read(&log, codex_line).tasks.len(),
            1,
            "resumed, not read twice"
        );
        assert!(!again.dirty, "nothing new: no write");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn claude_foreground_agent_and_denied_launch_are_not_running() {
        let tasks = feed(
            &[
                // A foreground agent's result, mentioning async_launched in its text.
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_f","content":"async_launched"}]},"toolUseResult":{"agentId":"a9","status":"completed"}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_d","name":"Bash","input":{"command":"sleep 9","run_in_background":true}}]}}"#,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_d","is_error":true,"content":"denied"}]}}"#,
            ],
            claude_line,
        );
        assert_eq!(tasks.len(), 1);
        assert_eq!(
            (tasks[0].id.as_str(), tasks[0].status.as_deref()),
            ("call:toolu_d", Some("failed"))
        );
    }

    #[test]
    fn claude_notifications_in_one_line_each_end_their_task() {
        let mut scan = Scan {
            tasks: vec![
                Task::running("b1".into(), "bash", "one", 0),
                Task::running("b2".into(), "bash", "two", 0),
            ],
            ..Scan::default()
        };
        claude_line(
            &mut scan,
            r#"{"type":"queue-operation","content":"<task-notification>\n<task-id>b1</task-id>\n<status>completed</status></task-notification><task-notification>\n<task-id>b2</task-id>\n<status>failed</status></task-notification>"}"#,
        );
        assert_eq!(scan.tasks[0].status.as_deref(), Some("completed"));
        assert_eq!(scan.tasks[1].status.as_deref(), Some("failed"));
    }

    #[test]
    fn claude_quoted_notification_and_pending_calls() {
        let mut scan = Scan::default();
        for line in [
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"a","run_in_background":true}},{"type":"tool_use","id":"toolu_2","name":"Bash","input":{"command":"b","run_in_background":true}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1"}]},"toolUseResult":{"backgroundTaskId":"bb1"}}"#,
            // A tool result quoting the markup does not end the task.
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_9","content":"<task-notification><task-id>bb1</task-id><status>completed</status>"}]}}"#,
        ] {
            claude_line(&mut scan, line);
        }
        let ids: Vec<_> = scan
            .tasks
            .iter()
            .map(|t| (t.id.as_str(), t.status.as_deref()))
            .collect();
        assert_eq!(ids, [("bb1", None), ("call:toolu_2", None)]);
    }

    #[test]
    fn codex_direct_exec_command_and_short_commands() {
        let tasks = feed(
            &[
                r#"{"timestamp":"2026-12-08T00:00:00.000Z","type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":"c1","arguments":"{\"cmd\":\"npm run dev\",\"yield_time_ms\":1000}"}}"#,
                r#"{"timestamp":"2026-12-08T00:00:01.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"Process running with session ID 4242\nOutput:\n"}}"#,
                r#"{"timestamp":"2026-12-08T00:00:02.000Z","type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":"c2","arguments":"{\"cmd\":\"ls\"}"}}"#,
                r#"{"timestamp":"2026-12-08T00:00:03.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"c2","output":"Process exited with code 0\nOutput:\nREADME.md"}}"#,
            ],
            codex_line,
        );
        assert_eq!(tasks.len(), 1);
        assert_eq!(
            (tasks[0].id.as_str(), tasks[0].title.as_str()),
            ("process:4242", "npm run dev")
        );
    }

    #[test]
    fn save_keeps_what_another_run_saved() {
        let dir = std::env::temp_dir().join(format!("herdr-sim-merge-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (a, b, state_path) = (
            dir.join("a.jsonl"),
            dir.join("b.jsonl"),
            dir.join("state.json"),
        );
        let line = "{\"type\":\"event_msg\",\"payload\":{\"type\":\"item_completed\",\"item\":{\"type\":\"SubAgentActivity\",\"kind\":\"started\",\"agent_thread_id\":\"t1\",\"agent_path\":\"/root/a\"}}}\n";
        fs::write(&a, line).unwrap();
        fs::write(&b, line).unwrap();
        // Two runs load the same (empty) state; each reads its own transcript.
        let (mut one, mut two) = (TaskState::load(&state_path), TaskState::load(&state_path));
        one.read(&a, codex_line);
        two.read(&b, codex_line);
        one.save(&state_path).unwrap();
        two.save(&state_path).unwrap();
        let both = TaskState::load(&state_path);
        assert_eq!(
            both.files.len(),
            2,
            "the later save kept the earlier one's file"
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
