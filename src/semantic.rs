//! Slow path. Runs off the hot path on a bounded queue: never per event, at most once per agent
//! turn and rate-limited. Always: deterministic extraction of explicit markers ("Decision:",
//! "Learned:"). Optionally (STATE_LLM=claude): one cheap model call per finished turn that turns
//! the turn's transcript delta into at most a few decisions and notes, and flags contradictions
//! with existing decisions. The transcript text is redacted, minimised, and never stored.

use crate::engine::Engine;
use crate::model::now_ms;
use crate::reactor::clip;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

#[derive(Debug)]
pub enum Job {
    TurnEnded { agent: String, transcript: String, cwd: String },
}

const MIN_GAP_MS: i64 = 90_000;
const MAX_DELTA: u64 = 48 * 1024;

pub fn llm_mode() -> Option<String> {
    std::env::var("STATE_LLM").ok().filter(|m| m == "claude")
}

fn redact(s: &str) -> String {
    crate::secrets::redact(s)
}

/// Text the harness wrote into the conversation, not the agent or the person: Claude Code's
/// <system-reminder> blocks ("Note: X changed on disk…"), command echoes and our own hook output.
fn strip_harness(t: &str) -> String {
    static RX: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let rx = RX.get_or_init(|| Regex::new(r"(?s)<(system-reminder|local-command-stdout|local-command-stderr|command-message|command-name|command-args|task-notification)>.*?</[a-z-]+>").unwrap());
    let t = rx.replace_all(t, "");
    t.lines().filter(|l| !l.contains("[state] ")).collect::<Vec<_>>().join("\n").trim().to_string()
}

/// New transcript text since the last offset: user/assistant text and the files tools touched,
/// plus the assistant's own words alone (the only place "Decision:"/"Note:" markers count).
fn transcript_delta(path: &str, offsets: &mut HashMap<String, u64>) -> (String, String) {
    let Ok(mut f) = std::fs::File::open(path) else { return Default::default() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let from = offsets.get(path).copied().unwrap_or(0).max(len.saturating_sub(MAX_DELTA * 4));
    offsets.insert(path.to_string(), len);
    if from >= len || f.seek(SeekFrom::Start(from)).is_err() {
        return Default::default();
    }
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    // (it may begin inside a letter, in a line that is cut and says nothing)
    let buf = String::from_utf8_lossy(&buf);
    let mut out = Vec::new();
    let mut said = Vec::new();
    for line in buf.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let role = v.pointer("/message/role").or_else(|| v.get("role")).or_else(|| v.pointer("/payload/role")).and_then(|r| r.as_str()).unwrap_or("");
        let content = v.pointer("/message/content").or_else(|| v.pointer("/payload/content")).cloned().unwrap_or(Value::Null);
        let items: Vec<Value> = match content {
            Value::Array(a) => a,
            Value::String(s) => vec![json!({"type": "text", "text": s})],
            _ => vec![],
        };
        for it in items {
            match it.get("type").and_then(|t| t.as_str()) {
                Some("text") | Some("output_text") | Some("input_text") => {
                    if let Some(t) = it.get("text").and_then(|t| t.as_str()) {
                        let t = strip_harness(t);
                        if !t.is_empty() {
                            out.push(format!("{role}: {}", clip(&t, 1500)));
                            if role == "assistant" {
                                said.push(t);
                            }
                        }
                    }
                }
                Some("tool_use") => {
                    let name = it.get("name").and_then(|n| n.as_str()).unwrap_or("");
                    let file = it.pointer("/input/file_path").and_then(|n| n.as_str()).unwrap_or("");
                    out.push(format!("tool: {name} {file}"));
                }
                _ => {}
            }
        }
    }
    (redact(tail(&out.join("\n"))), redact(tail(&said.join("\n"))))
}

fn tail(text: &str) -> &str {
    let start = text.len().saturating_sub(MAX_DELTA as usize);
    let start = (start..text.len()).find(|i| text.is_char_boundary(*i)).unwrap_or(text.len());
    &text[start..]
}

fn markers(text: &str) -> (Vec<String>, Vec<String>) {
    let mut d = Vec::new();
    let mut k = Vec::new();
    for line in text.lines() {
        let l = line.trim().trim_start_matches(['-', '*', ' ']);
        for (p, into) in [("Decision:", 0), ("Решение:", 0), ("Learned:", 1), ("Note:", 1), ("Вывод:", 1)] {
            if let Some(rest) = l.strip_prefix(p) {
                let rest = rest.trim().trim_matches('*').trim();
                if rest.len() > 8 {
                    if into == 0 {
                        d.push(clip(rest, 160));
                    } else {
                        k.push(clip(rest, 300));
                    }
                }
            }
        }
    }
    (d, k)
}

fn llm(prompt: &str) -> Option<String> {
    use std::io::Write;
    let mut child = std::process::Command::new("claude")
        .args(["-p", "--model", "haiku", "--output-format", "text", "--max-turns", "1"])
        .current_dir(std::env::temp_dir())
        .env("STATE_DISABLE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(prompt.as_bytes()).ok()?;
    let out = child.wait_with_output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

fn first_json(s: &str) -> Option<Value> {
    let start = s.find('{')?;
    let end = s.rfind('}')?;
    serde_json::from_str(&s[start..=end]).ok()
}

fn process(engine: &Arc<Engine>, job: Job, offsets: &mut HashMap<String, u64>, last_call: &mut HashMap<String, i64>) {
    let Job::TurnEnded { agent, transcript, cwd } = job;
    let (delta, said) = transcript_delta(&transcript, offsets);
    if delta.len() < 200 {
        return;
    }
    let call = |m: &str, p: Value| crate::rpc::call(engine, m, &p);
    let (ds, ks) = markers(&said);
    for d in ds {
        let _ = call("decision.record", json!({"agent": agent, "title": d, "rationale": "stated in the session", "evidence": ["transcript"]}));
    }
    for k in ks {
        let title = clip(&k, 80);
        let _ = call("memory.remember", json!({"agent": agent, "title": title, "body": k, "note_kind": "fact"}));
    }
    if llm_mode().is_none() {
        return;
    }
    let now = now_ms();
    if now - last_call.get(&agent).copied().unwrap_or(0) < MIN_GAP_MS {
        return;
    }
    // only turns that changed something are worth a model call
    let wrote = engine.read(|s| s.agents.get(&agent).map(|a| a.writes).unwrap_or(0));
    if wrote == 0 && delta.len() < 4000 {
        return;
    }
    last_call.insert(agent.clone(), now);
    let existing = engine.read(|s| {
        s.decisions.values().filter(|d| d.status == "active").map(|d| format!("{} | {} | topic={}", d.id, d.title, d.topic.clone().unwrap_or_default())).collect::<Vec<_>>().join("\n")
    });
    let prompt = format!(
        "You maintain the shared state of several AI coding agents working on one repository.\n\
From this transcript excerpt of one agent's turn, extract ONLY durable items another agent would need:\n\
- decisions: architectural/operational choices with their reason (not steps taken). Include a short topic key like \"auth.session\" and the chosen option.\n\
- knowledge: facts about the codebase or environment that stay true (APIs, conventions, gotchas). 1-2 sentences each.\n\
Return at most 3 of each; empty arrays are the normal answer. Never invent facts. Files are repo-relative paths.\n\
Also list ids of EXISTING decisions that a new decision contradicts.\n\
Existing decisions:\n{existing}\n\n\
Reply with JSON only: {{\"decisions\":[{{\"title\":\"\",\"rationale\":\"\",\"topic\":\"\",\"choice\":\"\",\"files\":[],\"contradicts\":[]}}],\"knowledge\":[{{\"title\":\"\",\"body\":\"\",\"keywords\":[],\"files\":[]}}]}}\n\n\
Transcript:\n{delta}"
    );
    let t0 = std::time::Instant::now();
    let out = llm(&prompt);
    engine.metrics.llm_calls.fetch_add(1, Relaxed);
    engine.metrics.llm_ms.fetch_add(t0.elapsed().as_millis() as u64, Relaxed);
    let Some(v) = out.as_deref().and_then(first_json) else { return };
    let _ = cwd;
    for d in v["decisions"].as_array().cloned().unwrap_or_default() {
        let r = call(
            "decision.record",
            json!({"agent": agent, "title": d["title"], "rationale": d["rationale"], "topic": d["topic"], "choice": d["choice"], "scope": d["files"], "evidence": ["extracted from transcript"]}),
        );
        if let (Ok(r), Some(contra)) = (r, d["contradicts"].as_array()) {
            for c in contra.iter().filter_map(|c| c.as_str()) {
                let _ = call("conflict.open", json!({"agent": agent, "conflict_kind": "contradiction", "title": format!("{} may contradict {c}", r["id"].as_str().unwrap_or("?")), "detail": d["title"], "refs": [r["id"], c]}));
            }
        }
    }
    for k in v["knowledge"].as_array().cloned().unwrap_or_default() {
        let _ = call("memory.remember", json!({"agent": agent, "title": k["title"], "body": k["body"], "keywords": k["keywords"], "anchors": k["files"], "note_kind": "fact"}));
    }
}

pub async fn run(engine: Arc<Engine>, mut rx: tokio::sync::mpsc::Receiver<Job>) {
    let mut offsets: HashMap<String, u64> = HashMap::new();
    let mut last_call: HashMap<String, i64> = HashMap::new();
    while let Some(job) = rx.recv().await {
        let e = engine.clone();
        let (o, l) = (std::mem::take(&mut offsets), std::mem::take(&mut last_call));
        let res = tokio::task::spawn_blocking(move || {
            let (mut o, mut l) = (o, l);
            process(&e, job, &mut o, &mut l);
            (o, l)
        })
        .await;
        if let Ok((o, l)) = res {
            offsets = o;
            last_call = l;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn secrets_are_redacted_without_panicking() {
        let out = super::redact("use API_KEY=abc123 and sk-ABCDEFGHIJKLMNOPQRST then Password: hunter2");
        assert!(!out.contains("abc123") && !out.contains("hunter2") && !out.contains("sk-ABCD"), "{out}");
    }
    /// Of a long transcript only the end is read, and that may begin inside a letter.
    #[test]
    fn a_long_transcript_is_read_from_the_middle_of_a_letter() {
        let path = crate::scratch::dir("sem-long").join("t.jsonl");
        let said = |t: &str| serde_json::json!({"message": {"role": "assistant", "content": t}}).to_string();
        for shift in ["", "."] {
            std::fs::write(&path, format!("{}\n{}\n", said(&"\u{44f}".repeat(super::MAX_DELTA as usize * 3)), said(&format!("Done.{shift}\nDecision: keep SQLite for edges")))).unwrap();
            let (_, said) = super::transcript_delta(path.to_str().unwrap(), &mut Default::default());
            assert_eq!(super::markers(&said).0, ["keep SQLite for edges"], "{shift}");
        }
    }

    #[test]
    fn harness_notes_never_become_notes() {
        use std::io::Write;
        let dir = crate::scratch::dir("sem");
        let path = dir.join("t.jsonl");
        let reminder = "<system-reminder>\nNote: /repo/Cargo.toml changed on disk since you last read it. That's usually deliberate.\n</system-reminder>";
        let lines = [
            serde_json::json!({"message": {"role": "user", "content": [{"type": "text", "text": format!("fix the bug\n{reminder}")}]}}),
            serde_json::json!({"message": {"role": "user", "content": "Note: the user says this, not the agent"}}),
            serde_json::json!({"message": {"role": "assistant", "content": [{"type": "text", "text": format!("Done.\n{reminder}\n**Learned:** the hook binary must stay std-only\nDecision: keep SQLite for edges")}]}}),
        ];
        let mut f = std::fs::File::create(&path).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
        let (all, said) = super::transcript_delta(path.to_str().unwrap(), &mut Default::default());
        assert!(!all.contains("changed on disk") && all.contains("fix the bug"), "{all}");
        let (d, k) = super::markers(&said);
        assert_eq!(d, vec!["keep SQLite for edges"]);
        assert_eq!(k, vec!["the hook binary must stay std-only"]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
