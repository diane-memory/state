//! The cloud server over HTTP: every workspace's RPC, hooks, edges and remote MCP (`Cloud` decides
//! who may do what), sign-in and joining a machine, the pages and downloads.

use crate::access;
use crate::accounts::{hash, hex, TokenInfo, CODE_GONE};
use crate::api::{header_text, ok, panicked};
use crate::cloud::{refusal_text, Cloud};
use crate::engine::Engine;
use crate::identities::edge_of;
use crate::model::slug_kind;
use axum::{
    body::Bytes,
    extract::{Path, State as AxState},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

type St = Arc<Cloud>;

/// A handler's answer; `Err` is a refusal, so that `?` ends a handler with it.
type Answer = Result<Response, Response>;

const SESSION: &str = "state_session";
const MONTH_S: u32 = 30 * 24 * 3600;

fn deny(code: StatusCode, msg: &str) -> Response {
    crate::errors::answer(code, msg)
}

fn refuse(code: StatusCode) -> impl Fn(String) -> Response {
    move |msg| deny(code, &msg)
}

fn cookie_name(ws: &str) -> String {
    format!("state_{}", ws.replace('-', "_"))
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    header_text(headers, "cookie")?.split(';').filter_map(|kv| kv.trim().split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| v.to_string())
}

/// The cookie of a workspace opened through a link; no `token` takes it away.
fn link_cookie(headers: &HeaderMap, ws: &str, token: Option<&str>) -> [(header::HeaderName, String); 1] {
    [(header::SET_COOKIE, format!("{}={}; HttpOnly; SameSite=Strict; Path=/w/{ws}/; Max-Age={}{}", cookie_name(ws), token.unwrap_or(""), token.map_or(0, |_| MONTH_S), secure(headers)))]
}

/// The cookie of a signed-in person; no `session` takes it away.
fn session_cookie(headers: &HeaderMap, session: Option<&str>) -> [(header::HeaderName, String); 1] {
    [(header::SET_COOKIE, format!("{SESSION}={}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}{}", session.unwrap_or(""), session.map_or(0, |_| MONTH_S), secure(headers)))]
}

fn secure(headers: &HeaderMap) -> &'static str {
    let https = header_text(headers, "x-forwarded-proto") == Some("https") || std::env::var("STATE_COOKIE_SECURE").is_ok();
    if https { "; Secure" } else { "" }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    header_text(headers, "authorization")?.strip_prefix("Bearer ").map(str::trim)
}

/// The caller's credential, and whether it is a cookie: a Bearer header (agents, edges, scripts) or
/// the dashboard's HttpOnly cookie. Tokens are never accepted in query strings, which end up in logs.
fn credential(headers: &HeaderMap, ws: &str) -> Option<(String, bool)> {
    if let Some(token) = bearer(headers) {
        return Some((token.to_string(), false));
    }
    let cookie = cookie(headers, &cookie_name(ws)).or_else(|| cookie(headers, SESSION).map(|v| format!("sess:{v}")))?;
    Some((cookie, true))
}

/// A cookie rides along on any request the browser makes: this header proves it came from our page.
fn from_our_page(headers: &HeaderMap) -> Result<(), Response> {
    if headers.contains_key("x-state") { Ok(()) } else { Err(deny(StatusCode::FORBIDDEN, "missing x-state header")) }
}

/// Authenticate a request for workspace `ws`; returns its engine and the token's identity.
fn gate(c: &Cloud, ws: &str, headers: &HeaderMap) -> Result<(Arc<Engine>, TokenInfo), Response> {
    let (token, by_cookie) = credential(headers, ws).ok_or_else(|| deny(StatusCode::UNAUTHORIZED, "missing token"))?;
    if by_cookie {
        from_our_page(headers)?;
    }
    admit(c, ws, &token)
}

/// `gate` for what only reads: a page's EventSource cannot send headers.
fn gate_to_read(c: &Cloud, ws: &str, headers: &HeaderMap) -> Result<(Arc<Engine>, TokenInfo), Response> {
    let (token, _) = credential(headers, ws).ok_or_else(|| deny(StatusCode::UNAUTHORIZED, "missing token"))?;
    admit(c, ws, &token)
}

fn admit(c: &Cloud, ws: &str, token: &str) -> Result<(Arc<Engine>, TokenInfo), Response> {
    let admitted = look_up(c, ws, token)?;
    if !c.knows(token) {
        c.vouch(token);
    }
    Ok(admitted)
}

fn look_up(c: &Cloud, ws: &str, token: &str) -> Result<(Arc<Engine>, TokenInfo), Response> {
    // the common case (a known token, an open workspace) never leaves the async thread
    if let Some((e, info)) = c.cached(token, ws).filter(|(_, info)| info.workspace == ws) {
        return Ok((e, info));
    }
    // accounts and workspace opens may hit Postgres through a blocking client: never on an async
    // worker thread
    tokio::task::block_in_place(|| {
        let info = match token.strip_prefix("sess:") {
            Some(sess) => c.auth_session(sess, ws).ok_or("you are not a member of this workspace (or your sign-in expired)"),
            None => c.auth(token).ok_or("invalid token"),
        };
        let info = info.map_err(|msg| deny(StatusCode::UNAUTHORIZED, msg))?;
        if info.workspace != ws {
            return Err(deny(StatusCode::FORBIDDEN, "token is for another workspace"));
        }
        let e = c.engine(ws).map_err(refuse(StatusCode::NOT_FOUND))?;
        Ok((e, info))
    })
}

// ---------------------------------------------------------------- a workspace

async fn rpc(AxState(c): AxState<St>, Path(ws): Path<String>, headers: HeaderMap, Json(mut body): Json<Value>) -> Answer {
    let (e, info) = gate(&c, &ws, &headers)?;
    crate::api::shape(&mut body).map_err(refuse(StatusCode::BAD_REQUEST))?;
    let method = body["method"].as_str().unwrap_or("").to_string();
    // who is looking: the dashboard's "Mine" filter
    if method == "whoami" {
        let name = info.owner_name.as_ref().unwrap_or(&info.name);
        return Ok(ok(json!({"owner": info.owner, "name": name, "token": info.name, "role": info.role, "operator": info.role != "agent"})));
    }
    c.authorize(&e, &ws, &info, &method, &mut body["params"]).map_err(refuse(StatusCode::FORBIDDEN))?;
    if crate::rpc::LINKS.contains(&method.as_str()) {
        body["params"]["dashboard"] = json!(dashboard(&headers, &ws));
    }
    if matches!(method.as_str(), "token.create" | "token.list" | "token.revoke") {
        return tokens(&c, &ws, &headers, &info, &method, &body["params"]);
    }
    if method == "state.wait" && body["params"]["events"] == json!(true) {
        e.live.lock().unwrap().edges.insert(info.name.clone(), crate::model::now_ms());
    }
    Ok(crate::api::rpc_body(e, body).await)
}

/// Admins manage the workspace's tokens over the same endpoint; an operator may make one.
fn tokens(c: &Cloud, ws: &str, headers: &HeaderMap, info: &TokenInfo, method: &str, p: &Value) -> Answer {
    if method == "token.create" {
        // (that only an admin makes an admin's is `access::decide`'s rule)
        let (name, role) = (slug_kind(p["name"].as_str().unwrap_or("agent")), p["role"].as_str().unwrap_or("agent"));
        let days = p["ttl_days"].as_i64().unwrap_or(0).clamp(0, 3650);
        let token = c.with_accounts(|acc| acc.create_token_expiring(ws, &name, role, days)).map_err(refuse(StatusCode::BAD_REQUEST))?;
        // the name it got: a taken one has a suffix
        let name = tokio::task::block_in_place(|| c.auth(&token)).map(|i| i.name).unwrap_or(name);
        let join = format!("state join {}/w/{ws}#token={token}", base_url(headers));
        return Ok(ok(json!({"token": token, "name": name, "role": role, "workspace": ws, "join": join})));
    }
    if info.role != "admin" {
        return Err(deny(StatusCode::FORBIDDEN, "only an admin manages tokens"));
    }
    let result = if method == "token.list" {
        c.with_accounts(|acc| acc.list_tokens(ws)).map(|t| json!({"tokens": t}))
    } else {
        let which = p["id"].as_str().or(p["name"].as_str()).unwrap_or("");
        let revoked = c.with_accounts(|acc| acc.revoke_token(ws, which));
        c.forget_credentials();
        revoked.map(|n| json!({"revoked": n}))
    };
    result.map(ok).map_err(refuse(StatusCode::BAD_REQUEST))
}

async fn hook(AxState(c): AxState<St>, Path((ws, kind)): Path<(String, String)>, headers: HeaderMap, body: Bytes) -> Answer {
    let (e, info) = gate(&c, &ws, &headers)?;
    // hooks speak for working agents only
    if !crate::callers::is_kind(&kind) {
        return Err(deny(StatusCode::BAD_REQUEST, "unknown agent kind"));
    }
    // a working directory on an edge (`<machine>:/path`) belongs to that machine's token: another
    // token can't place an agent there, where that machine's edge would act for it
    if let Some(m) = payload_edge(&body) {
        access::speaks_for(&info.name, Some(&m), None).map_err(|r| deny(StatusCode::FORBIDDEN, &refusal_text(r, &format!("{m}:"))))?;
    }
    // a payload State ignores (unreadable, no session) speaks for no agent and binds nothing
    let agent = match crate::dialects::session_of(&kind, &body) {
        Some(session) => {
            c.bind_family(&ws, &info.name, &kind, &session).map_err(refuse(StatusCode::FORBIDDEN))?;
            let agent = crate::sessions::agent_id(&kind, &session);
            c.bind_agent(&e, &ws, &info.name, &agent).map_err(refuse(StatusCode::FORBIDDEN))?;
            Some(agent)
        }
        None => None,
    };
    let out = tokio::task::spawn_blocking(move || {
        let out = crate::hooks::handle(&e, &kind, &body);
        c.own(&e, &info, agent);
        out
    });
    Ok(([(header::CONTENT_TYPE, "application/json")], out.await.unwrap_or_default()).into_response())
}

/// The machine a hook payload's working directory names, if it is on an edge.
fn payload_edge(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let machine = crate::hub::folders(&v).find_map(edge_of)?;
    Some(machine.to_string())
}

/// Edge endpoints: push batches, sync a worktree's index (manifest, then missing files), go on as
/// the machine this one was before it joined again.
async fn edge_call(AxState(c): AxState<St>, Path((ws, what)): Path<(String, String)>, headers: HeaderMap, Json(body): Json<Value>) -> Answer {
    let (e, info) = gate(&c, &ws, &headers)?;
    if what == "continue" {
        let (Some((new, _)), Some(old)) = (credential(&headers, &ws), body["token"].as_str()) else { return Err(deny(StatusCode::BAD_REQUEST, "missing 'token'")) };
        let name = c.with_accounts(|acc| acc.continue_token(&ws, &new, old));
        c.forget_credentials();
        return name.map(|name| ok(json!({"name": name}))).map_err(refuse(StatusCode::BAD_REQUEST));
    }
    // a push that can be read fails only on this side (storage, another server taking over): the
    // edge keeps its batches and sends them again
    let failed = if what == "push" && body["batches"].is_array() { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::BAD_REQUEST };
    let done = tokio::task::spawn_blocking(move || match what.as_str() {
        "push" => push(&c, &e, &ws, &info, body),
        "manifest" => crate::intake::manifest(&e, &info.name, &body),
        "files" => crate::intake::files(&e, &info.name, &body),
        _ => Err("unknown edge call".to_string()),
    });
    done.await.map_err(|_| panicked())?.map(ok).map_err(|e| deny(if e == crate::intake::ANOTHER_LOG { StatusCode::CONFLICT } else { failed }, &e))
}

fn push(c: &Cloud, e: &Engine, ws: &str, info: &TokenInfo, mut body: Value) -> Result<Value, String> {
    let dropped = family_filter(c, ws, &info.name, &mut body);
    let mut said = crate::intake::push(e, &info.name, &body)?;
    if dropped > 0 {
        said["refused"] = json!(said["refused"].as_u64().unwrap_or(0) + dropped as u64);
    }
    // the agents this machine introduced belong to the person who connected it
    c.own(e, info, said["seen"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).map(str::to_string));
    Ok(said)
}

/// Drops from an edge's push the sessions whose family another token holds (`Cloud::bind_family`): a
/// session family belongs to one token, an edge's as a hook's. Returns how many, for `refused`.
fn family_filter(c: &Cloud, ws: &str, edge: &str, body: &mut Value) -> usize {
    let mut dropped = 0;
    let batches = body.get_mut("batches").and_then(|b| b.as_array_mut());
    for bodies in batches.into_iter().flatten().filter_map(|b| b.get_mut("bodies")?.as_array_mut()) {
        let n = bodies.len();
        bodies.retain(|x| {
            let (kind, session) = (x["kind"].as_str().unwrap_or(""), x["session"].as_str().unwrap_or(""));
            x["type"] != "agent_seen" || session.is_empty() || c.bind_family(ws, edge, kind, session).is_ok()
        });
        dropped += n - bodies.len();
    }
    dropped
}

/// The dashboard trades its link token (from the URL fragment, which browsers never send to the
/// server) for an HttpOnly cookie scoped to this workspace.
async fn session(AxState(c): AxState<St>, Path(ws): Path<String>, headers: HeaderMap) -> Answer {
    let token = bearer(&headers).ok_or_else(|| deny(StatusCode::UNAUTHORIZED, "missing token"))?;
    let info = tokio::task::block_in_place(|| c.auth(token)).filter(|info| info.workspace == ws).ok_or_else(|| deny(StatusCode::UNAUTHORIZED, "invalid token"))?;
    Ok((link_cookie(&headers, &ws, Some(token)), Json(json!({"ok": true, "role": info.role, "name": info.name}))).into_response())
}

/// Sign out of a workspace opened through a link: this browser forgets the link's token.
async fn end_session(Path(ws): Path<String>, headers: HeaderMap) -> Answer {
    from_our_page(&headers)?;
    // the id goes into a header: only ids a workspace can have
    if !ws.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') {
        return Err(deny(StatusCode::NOT_FOUND, "no such workspace"));
    }
    Ok((link_cookie(&headers, &ws, None), Json(json!({"ok": true}))).into_response())
}

async fn stream(AxState(c): AxState<St>, Path(ws): Path<String>, headers: HeaderMap) -> Answer {
    let (e, _) = gate_to_read(&c, &ws, &headers)?;
    Ok(crate::api::sse(e).into_response())
}

/// Remote MCP (stateless JSON-RPC over HTTP POST) for agents that cannot run a local daemon.
/// The agent's identity is its token's name plus `X-State-Kind` (claude, codex, …).
async fn mcp(AxState(c): AxState<St>, Path(ws): Path<String>, headers: HeaderMap, Json(msg): Json<Value>) -> Answer {
    let (e, info) = gate(&c, &ws, &headers)?;
    let kind = header_text(&headers, "x-state-kind").unwrap_or("agent").to_string();
    if !crate::callers::is_kind(&kind) {
        return Err(deny(StatusCode::BAD_REQUEST, "unknown agent kind"));
    }
    let operator = info.role != "agent";
    let dashboard = dashboard(&headers, &ws);
    let said = tokio::task::spawn_blocking(move || {
        let agent = if operator {
            format!("human via {}", info.name)
        } else {
            let (id, _, bodies) = crate::sessions::ensure_agent(&e, &kind, &format!("remote:{}", info.name), "");
            if c.bind_agent(&e, &ws, &info.name, &id).is_err() {
                return Some(json!({"jsonrpc": "2.0", "id": msg["id"].clone(), "error": {"code": -32001, "message": "this agent belongs to another token"}}));
            }
            let _ = e.commit(&id, None, bodies);
            c.own(&e, &info, [id.clone()]);
            id
        };
        let ctx = crate::mcp::Ctx { kind: if operator { "human".into() } else { kind }, cwd: String::new(), process: None, agent: Some(agent), operator, channel: false };
        let call = |m: &str, mut p: Value, _ms: u64| {
            c.authorize(&e, &ws, &info, m, &mut p)?;
            // a remote long-poll must not hold a server thread for long
            if m == "state.wait" {
                p["timeout_s"] = json!(p["timeout_s"].as_u64().unwrap_or(10).min(10));
            }
            if crate::rpc::LINKS.contains(&m) {
                p["dashboard"] = json!(dashboard);
            }
            // (at home a seat is a folder's; this assistant has none)
            if m == "feed.take" {
                p["seat"] = json!(format!("token:{}", info.name));
            }
            crate::rpc::call(&e, m, &p)
        };
        crate::mcp::handle_message(&msg, &ctx, &call)
    });
    Ok(match said.await.unwrap_or(None) {
        Some(v) => Json(v).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    })
}

/// Hosted sign-up: create a workspace and return its admin token. Off unless the server sets
/// STATE_SIGNUP=open, or the caller presents STATE_ADMIN_KEY.
async fn create_workspace(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Answer {
    let open = std::env::var("STATE_SIGNUP").is_ok_and(|v| v == "open");
    let key_ok = std::env::var("STATE_ADMIN_KEY").is_ok_and(|k| k.len() >= 16 && header_text(&headers, "authorization") == Some(&format!("Bearer {k}")));
    if !open && !key_ok {
        return Err(deny(StatusCode::FORBIDDEN, "sign-up is closed on this server"));
    }
    let name: String = body["name"].as_str().unwrap_or("workspace").chars().take(60).collect();
    let (id, token) = c.with_accounts(|acc| acc.create_workspace(&name)).map_err(refuse(StatusCode::BAD_REQUEST))?;
    Ok(ok(json!({"workspace": id, "token": token, "dashboard": format!("/w/{id}/#token={token}")})))
}

// ---------------------------------------------------------------- people

fn base_url(headers: &HeaderMap) -> String {
    if let Ok(u) = std::env::var("STATE_PUBLIC_URL") {
        return u.trim_end_matches('/').to_string();
    }
    let host = header_text(headers, "host").unwrap_or("localhost:8080");
    let proto = header_text(headers, "x-forwarded-proto").unwrap_or("http");
    format!("{proto}://{host}")
}

/// The dashboard of a workspace, for links in answers.
fn dashboard(headers: &HeaderMap, ws: &str) -> String {
    format!("{}/w/{ws}", base_url(headers))
}

fn page(c: &Cloud, headers: &HeaderMap, html: &str) -> Html<String> {
    let cfg = json!({"firebase": c.firebase, "base": base_url(headers)});
    Html(html.replace("/*STATE_CONFIG*/null", &cfg.to_string()))
}

/// The signed-in person (session cookie + the X-State header that proves it is our page).
fn person(c: &Cloud, headers: &HeaderMap) -> Result<crate::auth::Person, Response> {
    from_our_page(headers)?;
    let person = cookie(headers, SESSION).and_then(|sess| c.with_accounts(|acc| acc.session(&sess)).inspect(|_| c.vouch(&format!("sess:{sess}"))));
    person.ok_or_else(|| deny(StatusCode::UNAUTHORIZED, "not signed in"))
}

async fn sign_in(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Answer {
    let Some(fb) = c.firebase.clone() else { return Err(deny(StatusCode::NOT_FOUND, "sign-in is not enabled on this server")) };
    let id_token = body["id_token"].as_str().unwrap_or("").to_string();
    let signed = tokio::task::spawn_blocking(move || -> Result<(crate::auth::Person, String), String> {
        let p = crate::auth::verify(&fb, &id_token)?;
        let mut acc = c.accounts.lock().unwrap();
        acc.upsert_user(&p)?;
        let sess = acc.new_session(&p.uid)?;
        Ok((p, sess))
    });
    let (p, sess) = signed.await.map_err(|_| panicked())?.map_err(refuse(StatusCode::UNAUTHORIZED))?;
    Ok((session_cookie(&headers, Some(&sess)), Json(json!({"ok": true, "user": {"email": p.email, "name": p.name}}))).into_response())
}

async fn sign_out(AxState(c): AxState<St>, headers: HeaderMap) -> Answer {
    from_our_page(&headers)?;
    if let Some(sess) = cookie(&headers, SESSION) {
        c.with_accounts(|acc| acc.drop_session(&sess));
        c.forget_session(&sess);
    }
    Ok((session_cookie(&headers, None), Json(json!({"ok": true}))).into_response())
}

async fn me(AxState(c): AxState<St>, headers: HeaderMap) -> Answer {
    let p = person(&c, &headers)?;
    let workspaces: Vec<Value> = c.with_accounts(|acc| acc.workspaces_of(&p.uid)).into_iter().map(|(id, name, role)| json!({"id": id, "name": name, "role": role})).collect();
    Ok(Json(json!({"ok": true, "user": {"email": p.email, "name": p.name}, "workspaces": workspaces})).into_response())
}

async fn my_workspace(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Answer {
    let p = person(&c, &headers)?;
    let name: String = body["name"].as_str().unwrap_or("").trim().chars().take(60).collect();
    if name.is_empty() {
        return Err(deny(StatusCode::BAD_REQUEST, "give the workspace a name"));
    }
    let made = c.with_accounts(|acc| {
        if acc.workspaces_of(&p.uid).len() >= 20 {
            return Err("you already have 20 workspaces".to_string());
        }
        let (id, _admin) = acc.create_workspace(&name)?;
        acc.add_member(&id, &p.uid, "admin")?;
        Ok(id)
    });
    let id = made.map_err(refuse(StatusCode::BAD_REQUEST))?;
    Ok(Json(json!({"ok": true, "id": id})).into_response())
}

/// A one-line command that connects a machine to a workspace the person runs.
async fn connect_machine(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Answer {
    let p = person(&c, &headers)?;
    let ws = body["ws"].as_str().unwrap_or("");
    let machine = slug_kind(body["name"].as_str().unwrap_or("machine"));
    let token = c.with_accounts(|acc| acc.machine_token(ws, &machine, &p.uid)).map_err(refuse(StatusCode::FORBIDDEN))?;
    Ok(Json(json!({"ok": true, "command": format!("state join {}/w/{ws}#token={token}", base_url(&headers))})).into_response())
}

// ---------------------------------------------------------------- device login (`state login`)

async fn device_start(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Answer {
    if c.firebase.is_none() {
        return Err(deny(StatusCode::NOT_FOUND, "sign-in is not enabled on this server: use `state join <workspace link>`"));
    }
    let name = slug_kind(body["name"].as_str().unwrap_or("machine"));
    let (device, code) = c.with_accounts(|acc| acc.device_start(&name)).map_err(refuse(StatusCode::INTERNAL_SERVER_ERROR))?;
    Ok(Json(json!({"ok": true, "device_code": device, "user_code": code, "verify_url": format!("{}/device?code={code}", base_url(&headers)), "interval": 2, "expires_in": 600})).into_response())
}

async fn device_poll(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    match c.with_accounts(|acc| acc.device_poll(body["device_code"].as_str().unwrap_or(""))) {
        None => deny(StatusCode::GONE, "this login expired: run `state login` again"),
        Some(None) => Json(json!({"ok": true, "status": "pending"})).into_response(),
        Some(Some((ws, token))) => Json(json!({"ok": true, "status": "approved", "workspace": ws, "token": token, "upstream": format!("{}/w/{ws}", base_url(&headers))})).into_response(),
    }
}

async fn device_info(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Answer {
    person(&c, &headers)?;
    let name = c.with_accounts(|acc| acc.device_name(body["user_code"].as_str().unwrap_or(""))).ok_or_else(|| deny(StatusCode::NOT_FOUND, CODE_GONE))?;
    Ok(Json(json!({"ok": true, "name": name})).into_response())
}

async fn device_approve(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Answer {
    let p = person(&c, &headers)?;
    let (code, ws) = (body["user_code"].as_str().unwrap_or(""), body["ws"].as_str().unwrap_or(""));
    let approved = c.with_accounts(|acc| {
        let name = acc.device_name(code).ok_or(CODE_GONE)?;
        acc.device_approve(code, ws, &p.uid).map(|()| name)
    });
    let name = approved.map_err(refuse(StatusCode::BAD_REQUEST))?;
    Ok(Json(json!({"ok": true, "name": name})).into_response())
}

// ---------------------------------------------------------------- install and agent-readable pages

const INSTALL: &str = include_str!("../web/install.sh");
const LLMS: &str = include_str!("../web/llms.txt");

fn text(body: impl IntoResponse, ctype: &'static str) -> Response {
    ([(header::CONTENT_TYPE, ctype), (header::CACHE_CONTROL, "public, max-age=300")], body).into_response()
}

const BINARIES: [&str; 2] = ["state", "state-hook"];
const PLATFORMS: [&str; 4] = ["linux-x86_64", "linux-arm64", "darwin-arm64", "darwin-x86_64"];

/// Prebuilt binaries shipped in the image (STATE_DIST, default /opt/state/dist/<platform>/<name>),
/// and the checksums install.sh verifies these downloads against.
async fn download(Path(file): Path<String>) -> Answer {
    let dir = std::path::PathBuf::from(std::env::var("STATE_DIST").unwrap_or_else(|_| "/opt/state/dist".into()));
    let builds: Vec<(String, std::path::PathBuf)> = PLATFORMS.iter().flat_map(|p| BINARIES.map(|b| (format!("{b}-{p}"), dir.join(p).join(b)))).collect();
    if file == "SHA256SUMS" {
        let sums = tokio::task::spawn_blocking(move || builds.into_iter().filter_map(|(name, path)| Some(format!("{}  {name}\n", hex(&Sha256::digest(std::fs::read(path).ok()?))))).collect::<String>());
        return Ok(text(sums.await.unwrap_or_default(), "text/plain; charset=utf-8"));
    }
    let (_, path) = builds.into_iter().find(|(name, _)| *name == file).ok_or_else(|| deny(StatusCode::NOT_FOUND, "no such download"))?;
    let bytes = tokio::task::spawn_blocking(move || std::fs::read(path).ok()).await.ok().flatten();
    Ok(text(bytes.ok_or_else(|| deny(StatusCode::NOT_FOUND, "this build is not available on this server"))?, "application/octet-stream"))
}

/// One workspace's health, in the shape of the local `/v1/health` (spec HTTP-6), for a token of it.
async fn ws_health(AxState(c): AxState<St>, Path(ws): Path<String>, headers: HeaderMap) -> Answer {
    let (e, _) = gate_to_read(&c, &ws, &headers)?;
    Ok(Json(json!({"ok": true, "protocol": crate::api::PROTOCOL, "version": e.durable_seq(), "skipped_events": e.skipped, "failed_steps": e.metrics.failed_steps.load(std::sync::atomic::Ordering::Relaxed), "problems": e.problems()})).into_response())
}

/// The server's health, across workspaces (for its operators; spec HTTP-6 deprecates it as the
/// protocol's health in favour of `/w/<ws>/v1/health`).
async fn health(AxState(c): AxState<St>) -> Json<Value> {
    let open = c.open_engines();
    let skipped: usize = open.iter().map(|e| e.skipped).sum();
    Json(json!({"ok": true, "release": env!("CARGO_PKG_VERSION"), "protocol": crate::api::PROTOCOL, "workspaces_open": open.len(), "skipped_events": skipped, "storage": if c.db_url.is_some() { "postgres" } else { "sqlite" }}))
}

pub(crate) const LANDING: &str = include_str!("../web/landing.html");
pub(crate) const APP: &str = include_str!("../web/app.html");
pub(crate) const PRIVACY: &str = include_str!("../web/privacy.html");
pub(crate) const TERMS: &str = include_str!("../web/terms.html");

pub fn router(c: St) -> Router {
    crate::brand::routes(Router::new())
        .route("/", get(|AxState(c): AxState<St>, h: HeaderMap| async move { page(&c, &h, LANDING) }))
        .route("/app", get(|AxState(c): AxState<St>, h: HeaderMap| async move { page(&c, &h, APP) }))
        .route("/device", get(|AxState(c): AxState<St>, h: HeaderMap| async move { page(&c, &h, APP) }))
        .route("/privacy", get(|| async { Html(PRIVACY) }))
        .route("/terms", get(|| async { Html(TERMS) }))
        .route("/healthz", get(health))
        .route("/install.sh", get(|h: HeaderMap| async move { text(INSTALL.replace("__BASE__", &base_url(&h)), "text/x-shellscript; charset=utf-8") }))
        .route("/llms.txt", get(|h: HeaderMap| async move { text(LLMS.replace("__BASE__", &base_url(&h)), "text/plain; charset=utf-8") }))
        .route("/dl/:file", get(download))
        .route("/docs", get(|| async { crate::docs::page("") }))
        .route("/docs/", get(|| async { crate::docs::page("") }))
        .route("/docs/:page", get(|Path(p): Path<String>| async move { crate::docs::page(&p) }))
        .route("/docs/img/:file", get(|Path(f): Path<String>| async move { crate::docs::image(&f) }))
        .route("/v1/auth/session", post(sign_in))
        .route("/v1/auth/logout", post(sign_out))
        .route("/v1/me", get(me))
        .route("/v1/me/workspaces", post(my_workspace))
        .route("/v1/me/connect", post(connect_machine))
        .route("/v1/device/start", post(device_start))
        .route("/v1/device/poll", post(device_poll))
        .route("/v1/device/info", post(device_info))
        .route("/v1/device/approve", post(device_approve))
        .route("/v1/workspaces", post(create_workspace))
        .route("/w/:ws/", get(|| async { crate::api::dashboard() }))
        .route("/w/:ws", get(|| async { crate::api::dashboard() }))
        .route("/w/:ws/v1/rpc", post(rpc))
        .route("/w/:ws/v1/hook/:kind", post(hook).layer(axum::extract::DefaultBodyLimit::max(16 << 20)))
        .route("/w/:ws/v1/edge/:what", post(edge_call).layer(axum::extract::DefaultBodyLimit::max(16 << 20)))
        .route("/w/:ws/v1/session", post(session).delete(end_session))
        .route("/w/:ws/v1/stream", get(stream))
        .route("/w/:ws/v1/health", get(ws_health))
        .route("/w/:ws/mcp", post(mcp))
        .layer(axum::middleware::from_fn_with_state(c.clone(), limit))
        .with_state(c)
}

/// The client's address as the proxy in front of us saw it (the last X-Forwarded-For hop: one
/// the client cannot forge), or the one it connects from.
fn client_addr(req: &axum::extract::Request) -> String {
    let direct = || req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map_or("direct".into(), |peer| peer.0.ip().to_string());
    header_text(req.headers(), "x-forwarded-for").and_then(|v| v.rsplit(',').next()).map_or_else(direct, |hop| hop.trim().to_string())
}

/// Request budgets. A credential (token, session) gets `STATE_RATE_PER_S` requests a second
/// (default 200) with bursts of ten seconds' worth. Anonymous writes (sign-up, sign-in, device
/// login) get 1 a second per address with bursts of 20, and so do requests with a credential that
/// was never good: a made-up one buys nothing. One that is good costs its address nothing. Pages
/// and docs are not limited.
async fn limit(AxState(c): AxState<St>, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let rate = crate::settings::number("STATE_RATE_PER_S", 200.0);
    let ws = req.uri().path().strip_prefix("/w/").and_then(|p| p.split('/').next()).unwrap_or("");
    // (a page looks at no credential: an old sign-in the browser still has says nothing there)
    let asks = req.method() == axum::http::Method::POST || req.uri().path().contains("/v1/");
    let cred = credential(req.headers(), ws).filter(|_| asks).map(|(cred, _)| cred);
    let address = format!("ip:{}", client_addr(&req));
    let (ok, stranger) = match cred {
        Some(cred) if c.knows(&cred) => (c.spend(&format!("c:{}", &hash(&cred)[..16]), rate, rate * 10.0), None),
        Some(cred) => (c.afford(&address, 1.0, 20.0, 0.0), Some(cred)),
        None if req.method() == axum::http::Method::POST => (c.spend(&address, 1.0, 20.0), None),
        None => (true, None),
    };
    if !ok {
        let mut r = deny(StatusCode::TOO_MANY_REQUESTS, "too many requests: slow down");
        r.headers_mut().insert(header::RETRY_AFTER, axum::http::HeaderValue::from_static("1"));
        return r;
    }
    let answer = next.run(req).await;
    if stranger.is_some_and(|cred| !c.knows(&cred)) {
        c.spend(&address, 1.0, 20.0);
    }
    answer
}
