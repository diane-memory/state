//! Agent teams of Claude Code. A teammate that runs in its lead's process looks like a subagent: the
//! lead's session, an agent id of its own. It goes on from turn to turn beside the lead and the others,
//! so they hear of each other's work as sessions do; ordinary subagents stay part of who started them.
//! (The payloads are those of Claude Code 2.1.356.)

use crate::overlap_test::{shop, Shop};
use crate::sessions::agent_id;
use serde_json::{json, Value};

const LEAD: &str = "lead";

/// Ids as Claude Code makes them: a teammate's has its name in it.
fn mate(name: &str) -> (String, String) {
    (format!("a{name}-{:0>16}", crate::index::hash_hex(name.as_bytes()).get(..12).unwrap()), name.to_string())
}

fn helper(n: u32) -> (String, String) {
    (format!("a{n:016x}"), "general-purpose".to_string())
}

struct Team(Shop);

impl Team {
    fn new(name: &str) -> Team {
        let t = Team(shop(&format!("team-{name}")));
        t.lead("SessionStart", json!({}));
        t.lead("UserPromptSubmit", json!({"prompt": "Lead the work on the list"}));
        t
    }
    /// One hook; what State adds to the context, or its refusal.
    fn hook(&self, who: Option<&(String, String)>, session: &str, event: &str, mut body: Value) -> String {
        body["hook_event_name"] = json!(event);
        body["session_id"] = json!(session);
        body["cwd"] = json!(self.0.dir("shop"));
        if let Some((id, role)) = who {
            body["agent_id"] = json!(id);
            body["agent_type"] = json!(role);
        }
        let out = crate::hooks::handle(&self.0.engine, "claude", body.to_string().as_bytes());
        let v = serde_json::from_str::<Value>(&out).unwrap_or_default();
        let said = |k: &str| v["hookSpecificOutput"][k].as_str().unwrap_or("").to_string();
        said("additionalContext") + &said("permissionDecisionReason")
    }
    fn lead(&self, event: &str, body: Value) -> String {
        self.hook(None, LEAD, event, body)
    }
    fn starts(&self, who: &(String, String)) -> String {
        self.hook(Some(who), LEAD, "SubagentStart", json!({}))
    }
    fn stops(&self, who: &(String, String)) {
        self.hook(Some(who), LEAD, "SubagentStop", json!({}));
    }
    /// The file gets the new text by the edit tool.
    fn edit(&self, who: Option<&(String, String)>, file: &str, change: impl Fn(String) -> String) -> String {
        let p = format!("{}/{file}", self.0.dir("shop"));
        let input = json!({"file_path": p});
        let before = self.hook(who, LEAD, "PreToolUse", json!({"tool_name": "Edit", "tool_input": input}));
        std::fs::write(&p, change(std::fs::read_to_string(&p).unwrap_or_default())).unwrap();
        before + &self.hook(who, LEAD, "PostToolUse", json!({"tool_name": "Edit", "tool_input": input, "tool_response": {}}))
    }
    fn adds(&self, who: &(String, String), file: &str, line: &str) -> String {
        self.edit(Some(who), file, |t| format!("{t}{line}\n"))
    }
    fn reads(&self, who: &(String, String), file: &str) -> String {
        self.hook(Some(who), LEAD, "PostToolUse", json!({"tool_name": "Read", "tool_input": {"file_path": format!("{}/{file}", self.0.dir("shop"))}, "tool_response": {}}))
    }
    /// A call of the lead that brings an answer.
    fn calls(&self, tool: &str, input: Value, answer: Value) -> String {
        self.lead("PostToolUse", json!({"tool_name": tool, "tool_input": input, "tool_response": answer}))
    }
    fn spawned(&self, id: &str, more: Value) {
        let mut answer = json!({"status": "teammate_spawned", "agent_id": id, "is_splitpane": false});
        answer.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        self.calls("Agent", json!({"prompt": "work"}), answer);
    }
    fn id(&self, who: &(String, String)) -> String {
        agent_id("claude", &format!("{LEAD}/{}", who.0))
    }
    fn status(&self, who: &(String, String)) -> String {
        self.0.engine.read(|s| s.agents[&self.id(who)].status.clone())
    }
    /// All the news made for an agent, delivered or not: (kind, text).
    fn told(&self, id: &str) -> Vec<(String, String)> {
        self.0.engine.read(|s| s.notifications.values().filter(|n| n.agent == id && !n.text.is_empty()).map(|n| (n.kind.clone(), n.text.clone())).collect())
    }
    fn rpc(&self, id: &str, method: &str, mut p: Value) -> Result<Value, String> {
        p["agent"] = json!(id);
        crate::rpc::call(&self.0.engine, method, &p)
    }
    fn tell(&self, id: &str, to: &str, text: &str) -> Result<Value, String> {
        self.rpc(id, "note.send", json!({"to": to, "text": text}))
    }
}

/// `one` and `two` change one file, and `one` a function that the new code of `two` calls.
fn same_work(t: &Team, one: &(String, String), two: &(String, String)) -> [String; 2] {
    t.starts(one);
    t.starts(two);
    t.edit(Some(one), "src/list.js", |s| s + "export function tax(amount, rate) { return amount * rate; }\n");
    let mut heard = t.adds(two, "src/list.js", "// two");
    heard += &t.adds(two, "src/invoice.js", "import { tax } from './list.js';\nexport const invoice = (n) => n + tax(n, 0.2);");
    let other = t.edit(Some(one), "src/list.js", |s| s.replace("tax(amount, rate)", "tax({ amount, rate })"));
    heard += &t.reads(two, "src/app.js");
    [other, heard]
}

#[test]
fn teammates_hear_of_each_others_work() {
    let t = Team::new("work");
    let (alpha, beta) = (mate("alpha"), mate("beta"));
    let [a, b] = same_work(&t, &alpha, &beta);
    assert!(a.contains("[check] claude · shop ↳ beta also changed src/list.js in this same folder"), "{a}");
    assert!(b.contains("[check] claude · shop ↳ alpha also changed src/list.js in this same folder"), "{b}");
    assert!(b.contains("[act] claude · shop ↳ alpha changed the public API of src/list.js") && b.contains("src/invoice.js"), "{b}");
    // the lead's own work is no less another's
    let lead = t.edit(None, "src/list.js", |s| s + "// lead\n");
    assert!(lead.contains("also changed src/list.js in this same folder"), "{lead}");
    // and what is not committed is named, whose it is, before somebody commits all of it
    t.0.scan("shop");
    let git = t.hook(Some(&beta), LEAD, "PreToolUse", json!({"tool_name": "Bash", "tool_input": {"command": "git add -A"}}));
    assert!(git.contains("Uncommitted in this folder and not yours: src/list.js (claude · shop") && !git.contains("invoice.js"), "{git}");
}

/// The same steps by subagents: one party with each other and with their lead, as ever.
#[test]
fn ordinary_subagents_hear_nothing_of_each_other() {
    let t = Team::new("helpers");
    let (one, two) = (helper(1), helper(2));
    let said = same_work(&t, &one, &two).join("");
    assert!(!said.contains("also changed") && !said.contains("changed the public API") && !said.contains("here too now"), "{said}");
    t.0.scan("shop");
    let git = t.hook(Some(&two), LEAD, "PreToolUse", json!({"tool_name": "Bash", "tool_input": {"command": "git add -A"}}));
    assert!(!git.contains("not yours"), "{git}");
    assert_eq!((t.told(&t.id(&one)), t.told(&t.id(&two)), t.told(&agent_id("claude", LEAD))), (vec![], vec![], vec![]));
    t.stops(&one);
    assert_eq!(t.status(&one), "ended");
}

/// Whose helper a subagent is, its hooks do not say: a teammate's own is apart from nobody.
#[test]
fn a_teammates_subagent_is_no_party_of_its_own() {
    let t = Team::new("nested");
    let (alpha, beta, sub) = (mate("alpha"), mate("beta"), helper(3));
    t.starts(&alpha);
    t.starts(&beta);
    t.starts(&sub);
    t.adds(&sub, "src/list.js", "// sub");
    let said = t.adds(&alpha, "src/list.js", "// alpha") + &t.adds(&sub, "src/list.js", "// sub again");
    assert!(!said.contains("also changed"), "{said}");
    // (the two teammates do hear, of each other)
    let said = t.adds(&beta, "src/list.js", "// beta");
    assert!(said.contains("↳ alpha also changed src/list.js") && !said.contains("general-purpose"), "{said}");
}

/// The tool that started it says that it is a teammate, also when its id has another form; one that
/// neither tells is taken for a subagent, and one in a pane of its own is a session.
#[test]
fn how_a_teammate_is_known() {
    let t = Team::new("known");
    let odd = |n: &str| (format!("x-{n}"), "general-purpose".to_string());
    let known = |who: &(String, String)| t.0.engine.read(|s| s.agents[&t.id(who)].teammate);
    let [first, late, never, pane] = ["first", "late", "never", "pane"].map(odd);
    t.spawned(&first.0, json!({}));
    t.starts(&first);
    assert!(known(&first));
    // (its first hook may come before the answer)
    t.starts(&late);
    assert!(!known(&late));
    t.spawned(&late.0, json!({}));
    t.reads(&late, "src/app.js");
    assert!(known(&late));
    t.starts(&never);
    t.spawned(&pane.0, json!({"is_splitpane": true}));
    t.starts(&pane);
    assert!(!known(&never) && !known(&pane));
    // the form alone, and only with the name it holds
    let (alpha, other) = (mate("alpha"), (mate("alpha").0, "Explore".to_string()));
    t.starts(&other);
    assert!(!known(&other));
    t.reads(&alpha, "src/app.js");
    assert!(known(&alpha));
    // it stays one when a later hook says less
    t.reads(&other, "src/app.js");
    assert!(known(&alpha));
}

/// Between two turns it waits, and news waits for it.
#[test]
fn a_teammate_is_idle_between_turns_and_hears_what_came_meanwhile() {
    let t = Team::new("idle");
    let (alpha, beta) = (mate("alpha"), mate("beta"));
    t.starts(&alpha);
    t.starts(&beta);
    t.adds(&alpha, "src/list.js", "// alpha");
    t.stops(&alpha);
    assert_eq!(t.status(&alpha), "idle");
    t.adds(&beta, "src/list.js", "// beta");
    let said = t.starts(&alpha);
    assert!(said.contains("↳ beta also changed src/list.js"), "{said}");
    assert_eq!(t.status(&alpha), "active");
}

/// Nothing lives for ever: it ends when it agreed to shut down, when it is stopped, with its lead, and
/// after hours without a word.
#[test]
fn a_teammate_ends() {
    let t = Team::new("ends");
    let all @ [alpha, beta, gamma, delta] = &["alpha", "beta-two", "gamma", "delta"].map(mate);
    all.iter().for_each(|m| drop(t.starts(m)));
    let answers = |who, approve: bool| t.hook(Some(who), LEAD, "PostToolUse", json!({"tool_name": "SendMessage", "tool_input": {"to": "team-lead", "message": {"type": "shutdown_response", "approve": approve}}, "tool_response": {"success": true}}));
    answers(alpha, true);
    answers(gamma, false);
    all.iter().for_each(|m| t.stops(m));
    assert_eq!([alpha, beta, gamma, delta].map(|m| t.status(m)), ["ended", "idle", "idle", "idle"]);
    t.calls("TaskStop", json!({"task_id": "beta-two"}), json!({"message": "Successfully stopped", "task_type": "in_process_teammate"}));
    assert_eq!([beta, gamma].map(|m| t.status(m)), ["ended", "idle"]);
    // (one that is written to again comes back)
    t.starts(beta);
    t.stops(beta);
    assert_eq!(t.status(beta), "idle");
    let hours = |n: i64| crate::model::now_ms() + n * 3_600_000;
    let ended = |now| t.0.engine.read(|s| crate::housekeeping::due(s, now)).into_iter().any(|b| matches!(b, crate::model::Body::AgentState { agent, status } if agent == t.id(gamma) && status == "ended"));
    assert!(!ended(hours(1)) && ended(hours(4)));
    t.lead("SessionEnd", json!({}));
    assert_eq!([beta, gamma, delta].map(|m| t.status(m)), ["ended", "ended", "ended"]);
}

#[test]
fn a_teammate_is_written_to_by_its_name() {
    let t = Team::new("mail");
    let (api, tests, sub) = (mate("api"), mate("api-tests"), helper(4));
    for m in [&api, &tests, &sub] {
        t.starts(m);
    }
    // a session on a branch whose name has the teammate's in it
    t.0.engine.commit("claude-9", None, vec![crate::model::Body::AgentSeen { agent: "claude-9".into(), kind: "claude".into(), name: "claude · api".into(), session: "nine".into(), cwd: "/elsewhere".into(), repo: None, worktree: None, branch: Some("api".into()), teammate: false }]).unwrap();
    let lead = agent_id("claude", LEAD);
    let got = |id: &str, text: &str| t.told(id).iter().any(|(k, x)| k == "directive" && x.contains(text));
    for (from, to, text) in [(&lead, "api", "from the lead"), (&t.id(&tests), "@api", "from a teammate")] {
        t.tell(from, to, text).unwrap();
        assert!(got(&t.id(&api), text) && !got(&t.id(&tests), text) && !got("claude-9", text), "{to}");
    }
    // for one outside the team a session comes first
    t.tell("claude-9", "api-tests", "from outside").unwrap();
    assert!(got(&t.id(&tests), "from outside"));
    t.tell("claude-9", "api", "not to myself").unwrap();
    assert!(got(&t.id(&api), "not to myself") && !got(&t.id(&tests), "not to myself"));
    // the lead's name is in all their names, and still means the lead
    t.tell(&t.id(&api), "claude · shop", "to the lead").unwrap();
    assert!(got(&lead, "to the lead") && !got(&t.id(&tests), "to the lead"));
    // everyone: the sessions and the teammates, idle ones too; a subagent has its lead for that
    t.stops(&tests);
    t.tell(&lead, "all", "to everyone").unwrap();
    assert!([&t.id(&api), &t.id(&tests), "claude-9"].iter().all(|id| got(id, "to everyone")) && !got(&t.id(&sub), "to everyone") && !got(&lead, "to everyone"));
    assert!(t.starts(&tests).contains("to everyone"));
}

/// A team is one job: what one of them locked keeps out nobody of it, a claim held in the lead's name is
/// no news to who asked for it, and a pause of the lead holds all.
#[test]
fn a_team_shares_its_locks_and_a_pause() {
    let t = Team::new("locks");
    let (alpha, beta) = (mate("alpha"), mate("beta"));
    t.starts(&alpha);
    t.starts(&beta);
    t.rpc(&t.id(&alpha), "claim.acquire", json!({"resources": ["package-lock.json", "src/list.js"]})).unwrap();
    let write = |who| t.hook(Some(who), LEAD, "PreToolUse", json!({"tool_name": "Write", "tool_input": {"file_path": format!("{}/package-lock.json", t.0.dir("shop"))}}));
    assert_eq!(write(&beta), "");
    t.rpc(&t.id(&alpha), "intent.set", json!({"text": "sort the list", "resources": ["src/list.js"]})).unwrap();
    assert!(!t.told(&t.id(&alpha)).iter().any(|(k, _)| k == "intention"), "{:?}", t.told(&t.id(&alpha)));
    // (it is his work, not the lead's: he hears of a change there, and the others that he is on it)
    t.edit(Some(&beta), "src/list.js", |s| s.replace("export const list", "export const lines"));
    let changed = |id: &str| t.told(id).iter().any(|(k, _)| k == "contract_changed");
    assert!(changed(&t.id(&alpha)) && !changed(&agent_id("claude", LEAD)));
    t.rpc(&t.id(&beta), "intent.set", json!({"text": "name the list", "resources": ["src/list.js"]})).unwrap();
    assert!(t.told(&t.id(&beta)).iter().any(|(k, x)| k == "intention" && x.contains("↳ alpha claimed it") && !x.contains("shop claimed")), "{:?}", t.told(&t.id(&beta)));
    crate::rpc::call(&t.0.engine, "agent.control", &json!({"kind": "human", "id": agent_id("claude", LEAD), "paused": true})).unwrap();
    assert!(write(&beta).contains("The session you work for is paused"));
}

/// Five of a team on one file, in one folder. Each hears once that others are on it, whoever joins
/// later: among five each would else hear of four, and of more with a larger team.
#[test]
fn a_shared_file_is_told_once_to_each_of_a_team() {
    let t = Team::new("five");
    let team = ["ana", "ben", "cleo", "dan", "eve"].map(mate);
    let lines = |kind: &str| team.each_ref().map(|m| t.told(&t.id(m)).iter().filter(|(k, _)| k == kind).count());
    team.iter().for_each(|m| drop(t.starts(m)));
    for m in &team {
        t.rpc(&t.id(m), "intent.set", json!({"text": format!("{}'s part", m.1), "resources": ["src/list.js"]})).unwrap();
        t.reads(m, "src/app.js");
    }
    // (the first is told when the second comes, the others who is there when they come)
    assert_eq!(lines("intention"), [1, 1, 1, 1, 1]);
    let mut said = team.each_ref().map(|_| String::new());
    for _ in 0..3 {
        for (i, m) in team.iter().enumerate() {
            said[i] += &t.adds(m, "src/list.js", &format!("// {}", m.1));
        }
    }
    assert_eq!(lines("overlap"), [1, 1, 1, 1, 1]);
    for (i, said) in said.iter().enumerate() {
        assert_eq!(said.matches("also changed src/list.js").count(), 1, "{}: {said}", team[i].1);
    }
    // the last to come is told of all of them in one line
    assert!(said[4].contains("↳ ana and 3 more also changed"), "{}", said[4]);
}

/// The lead was told that it works alone, a teammate starts so: each hears once that this is over, and
/// not that a claim would keep the others out.
#[test]
fn a_team_is_company() {
    let t = Team::new("company");
    let (alpha, beta) = (mate("alpha"), mate("beta"));
    t.starts(&alpha);
    assert!(!t.reads(&alpha, "src/app.js").contains("here too now"), "its lead is no news");
    t.starts(&beta);
    t.reads(&beta, "src/app.js");
    t.adds(&beta, "src/new.js", "// beta");
    let said = t.reads(&alpha, "src/app.js");
    assert!(said.contains("↳ beta on main works here too now, in your team") && said.contains("state_intend") && !said.contains("state_claim"), "{said}");
    assert!(!t.reads(&alpha, "src/app.js").contains("here too now"));
    let lead = t.calls("Agent", json!({}), json!({}));
    // (whom it names is who was seen last, and both may have been in one millisecond)
    assert!(lead.contains("on main and 1 more work here too now, in your team"), "{lead}");
}

/// A change that no tool call explains is not the lead's because it has the session: the others would
/// be told of an edit it did not make.
#[test]
fn a_change_nobody_reported_is_not_put_down_to_the_lead() {
    let t = Team::new("whose");
    let (alpha, beta) = (mate("alpha"), mate("beta"));
    let sub = helper(5);
    let writer = |who: Option<&(String, String)>, id: &str| t.hook(who, LEAD, "PreToolUse", json!({"tool_name": "Bash", "tool_use_id": id, "tool_input": {"command": "make all"}}));
    t.starts(&alpha);
    t.starts(&beta);
    t.starts(&sub);
    writer(Some(&alpha), "a");
    writer(Some(&beta), "b");
    let place = t.0.engine.place(&t.0.dir("shop")).unwrap();
    std::fs::write(format!("{}/src/made.js", t.0.dir("shop")), "export const made = 1;\n").unwrap();
    let who = || crate::credit::writer(&t.0.engine, &place.toplevel, &place.root, "src/made.js", &crate::index::file_res(&place.repo, "src/made.js"), None);
    assert_eq!(who(), None, "two teammates' commands ran");
    let lead = agent_id("claude", LEAD);
    t.0.scan("shop");
    assert!(!t.0.engine.read(|s| s.touches.values().any(|by| by.contains_key(&lead))));
    // and when no command ran, it is whose who changed the file last by a tool
    let t = Team::new("whose-file");
    t.starts(&alpha);
    t.adds(&alpha, "src/list.js", "// alpha");
    // (a file is dated by a clock that ticks every few milliseconds: this is after the edit)
    std::thread::sleep(std::time::Duration::from_millis(50));
    std::fs::write(format!("{}/src/list.js", t.0.dir("shop")), "export const list = [1];\n").unwrap();
    let place = t.0.engine.place(&t.0.dir("shop")).unwrap();
    let who = crate::credit::writer(&t.0.engine, &place.toplevel, &place.root, "src/list.js", &crate::index::file_res(&place.repo, "src/list.js"), Some(&lead));
    assert_eq!(who, Some(t.id(&alpha)));
}

/// A log from before says nothing of teammates, and one without any is as short as it was.
#[test]
fn the_field_is_there_only_for_a_teammate() {
    let t = Team::new("log");
    let (alpha, sub) = (mate("alpha"), helper(6));
    t.starts(&alpha);
    t.starts(&sub);
    let field = |who| t.0.engine.read(|s| serde_json::to_value(&s.agents[&t.id(who)]).unwrap()["teammate"].clone());
    assert_eq!((field(&alpha), field(&sub)), (json!(true), Value::Null));
    let old = json!({"type": "agent_seen", "agent": "claude-1", "kind": "claude", "name": "claude · shop · alpha", "session": "s/aalpha-0123456789abcdef", "cwd": "/r"});
    let crate::model::Body::AgentSeen { teammate, .. } = serde_json::from_value(old).unwrap() else { unreachable!() };
    assert!(!teammate);
}
