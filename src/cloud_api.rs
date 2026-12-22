//! The cloud server over HTTP: every workspace's RPC, hooks, edges and remote MCP (`Cloud` decides
//! who may do what), sign-in and joining a machine, the pages and downloads.

use crate::access;
use crate::accounts::{hash, TokenInfo};
use crate::cloud::{refusal_text, Cloud};
use crate::engine::Engine;
use crate::identities::edge_of;
use crate::model::Body;
use axum::{
    body::Bytes,
    extract::{Path, Query, State as AxState},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;

type St = Arc<Cloud>;

fn cookie_name(ws: &str) -> String {
    format!("state_{}", ws.replace('-', "_"))
}

/// The caller's token: a Bearer header (agents, edges, scripts) or the dashboard's HttpOnly
/// cookie. Tokens are never accepted in query strings, which end up in logs.
fn bearer(headers: &HeaderMap, ws: &str) -> Option<(String, bool)> {
    if let Some(t) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")) {
        return Some((t.trim().to_string(), false));
    }
    let name = cookie_name(ws);
    cookie(headers, &name).map(|v| (v, true)).or_else(|| cookie(headers, SESSION).map(|v| (format!("sess:{v}"), true)))
}

const SESSION: &str = "state_session";

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(header::COOKIE).and_then(|v| v.to_str().ok()).and_then(|c| c.split(';').filter_map(|kv| kv.trim().split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| v.to_string()))
}

fn deny(code: StatusCode, msg: &str) -> Response {
    crate::errors::answer(code, msg)
}

/// Authenticate a request for workspace `ws`; returns its engine and the token's identity.
/// Accounts and workspace opens may hit Postgres through a blocking client: never on an async
/// worker thread.
fn gate(c: &Cloud, ws: &str, headers: &HeaderMap, q: &HashMap<String, String>) -> Result<(Arc<Engine>, TokenInfo), Response> {
    // the common case (a known token, an open workspace) never leaves the async thread
    if let Some((tok, by_cookie)) = bearer(headers, ws) {
        if !(by_cookie && headers.get("x-state").is_none()) {
            if let Some((e, info)) = c.cached(&tok, ws) {
                if info.workspace == ws {
                    return Ok((e, info));
                }
            }
        }
    }
    tokio::task::block_in_place(|| gate_sync(c, ws, headers, q, false))
}

fn gate_sync(c: &Cloud, ws: &str, headers: &HeaderMap, _q: &HashMap<String, String>, read_stream: bool) -> Result<(Arc<Engine>, TokenInfo), Response> {
    let Some((tok, by_cookie)) = bearer(headers, ws) else { return Err(deny(StatusCode::UNAUTHORIZED, "missing token")) };
    // a cookie rides along on any request the browser makes: demand proof it came from our page
    // (EventSource cannot send headers; the stream only reads)
    if by_cookie && headers.get("x-state").is_none() && !read_stream {
        return Err(deny(StatusCode::FORBIDDEN, "missing x-state header"));
    }
    let info = match tok.strip_prefix("sess:") {
        Some(sess) => c.auth_session(sess, ws),
        None => c.auth(&tok),
    };
    let Some(info) = info else {
        let msg = if tok.starts_with("sess:") { "you are not a member of this workspace (or your sign-in expired)" } else { "invalid token" };
        return Err(deny(StatusCode::UNAUTHORIZED, msg));
    };
    if info.workspace != ws {
        return Err(deny(StatusCode::FORBIDDEN, "token is for another workspace"));
    }
    let e = c.engine(ws).map_err(|m| deny(StatusCode::NOT_FOUND, &m))?;
    Ok((e, info))
}

/// Drops from an edge's push the sessions whose family another token holds (`Cloud::bind_family`).
fn family_filter(c: &Cloud, ws: &str, edge: &str, body: &mut Value) -> usize {
    let mut dropped = 0;
    for b in body["batches"].as_array_mut().into_iter().flatten() {
        if let Some(bodies) = b["bodies"].as_array_mut() {
            let n = bodies.len();
            bodies.retain(|x| {
                if x["type"] != "agent_seen" {
                    return true;
                }
                let (kind, session) = (x["kind"].as_str().unwrap_or(""), x["session"].as_str().unwrap_or(""));
                session.is_empty() || c.bind_family(ws, edge, kind, session).is_ok()
            });
            dropped += n - bodies.len();
        }
    }
    dropped
}

/// The machine a hook payload's working directory names, if it is on an edge: every field a
/// supported agent kind takes its working directory from.
fn payload_edge(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let found = [&v["cwd"], &v["workspacePaths"][0], &v["workspace_roots"][0]].into_iter().filter_map(|x| x.as_str()).find_map(|c| edge_of(c).map(str::to_string));
    found
}

async fn rpc(AxState(c): AxState<St>, Path(ws): Path<String>, Query(q): Query<HashMap<String, String>>, headers: HeaderMap, Json(mut body): Json<Value>) -> Response {
    let (e, info) = match gate(&c, &ws, &headers, &q) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let method = body["method"].as_str().unwrap_or("").to_string();
    // who is looking: the dashboard's "Mine" filter
    if method == "whoami" {
        return Json(json!({"ok": true, "result": {"owner": info.owner, "name": info.owner_name.clone().unwrap_or(info.name.clone()), "role": info.role, "operator": info.role != "agent"}})).into_response();
    }
    if let Err(m) = c.authorize(&e, &ws, &info, &method, &mut body["params"]) {
        return deny(StatusCode::FORBIDDEN, &m);
    }
    if method == "state.wait" && body["params"]["events"] == json!(true) {
        e.live.lock().unwrap().edges.insert(info.name.clone(), crate::model::now_ms());
    }
    // admins manage the workspace's tokens over the same endpoint
    if method == "token.create" {
        let p = &body["params"];
        let (name, role) = (crate::model::slug_kind(p["name"].as_str().unwrap_or("agent")), p["role"].as_str().unwrap_or("agent").to_string());
        if role == "admin" && info.role != "admin" {
            return deny(StatusCode::FORBIDDEN, "only an admin can make admin tokens");
        }
        let days = p["ttl_days"].as_i64().unwrap_or(0).clamp(0, 3650);
        return match c.with_accounts(|acc| acc.create_token_expiring(&ws, &name, &role, days)) {
            Ok(t) => {
                // the name it got: a taken one has a suffix
                let name = tokio::task::block_in_place(|| c.auth(&t)).map(|i| i.name).unwrap_or(name);
                let join = format!("state join {}/w/{ws}#token={t}", base_url(&headers));
                Json(json!({"ok": true, "result": {"token": t, "name": name, "role": role, "workspace": ws, "join": join}})).into_response()
            }
            Err(m) => deny(StatusCode::BAD_REQUEST, &m),
        };
    }
    if method == "token.list" || method == "token.revoke" {
        if info.role != "admin" {
            return deny(StatusCode::FORBIDDEN, "only an admin manages tokens");
        }
        let p = body["params"].clone();
        let res = tokio::task::block_in_place(|| {
            let mut acc = c.accounts.lock().unwrap();
            if method == "token.list" {
                acc.list_tokens(&ws).map(|t| json!({"tokens": t}))
            } else {
                acc.revoke_token(&ws, p["id"].as_str().or(p["name"].as_str()).unwrap_or("")).map(|n| json!({"revoked": n}))
            }
        });
        if method == "token.revoke" {
            c.forget_credentials();
        }
        return match res {
            Ok(r) => Json(json!({"ok": true, "result": r})).into_response(),
            Err(m) => deny(StatusCode::BAD_REQUEST, &m),
        };
    }
    crate::api::rpc_body(e, body).await
}

async fn hook(AxState(c): AxState<St>, Path((ws, kind)): Path<(String, String)>, Query(q): Query<HashMap<String, String>>, headers: HeaderMap, body: Bytes) -> Response {
    let (e, info) = match gate(&c, &ws, &headers, &q) {
        Ok(x) => x,
        Err(r) => return r,
    };
    // hooks speak for working agents only
    if !crate::callers::is_kind(&kind) {
        return deny(StatusCode::BAD_REQUEST, "unknown agent kind");
    }
    // a payload State ignores (unreadable, no session) speaks for no agent and binds nothing
    let session = crate::hooks::session_of(&kind, &body);
    let agent = session.as_ref().map(|s| crate::hooks::agent_id(&kind, s));
    // a working directory on an edge (`<machine>:/path`) belongs to that machine's token: another
    // token can't place an agent there, where that machine's edge would act for it
    if let Some(m) = payload_edge(&body) {
        if let Err(r) = access::speaks_for(&info.name, Some(&m), None) {
            return deny(StatusCode::FORBIDDEN, &refusal_text(r, &format!("{m}:")));
        }
    }
    if let Some(s) = &session {
        if let Err(m) = c.bind_family(&ws, &info.name, &kind, s) {
            return deny(StatusCode::FORBIDDEN, &m);
        }
    }
    if let Some(a) = &agent {
        if let Err(m) = c.bind_agent(&e, &ws, &info.name, a) {
            return deny(StatusCode::FORBIDDEN, &m);
        }
    }
    let out = tokio::task::spawn_blocking(move || {
        let out = crate::hooks::handle(&e, &kind, &body);
        if let Some(a) = &agent {
            c.own(&e, &info, a);
        }
        out
    })
    .await
    .unwrap_or_default();
    ([(header::CONTENT_TYPE, "application/json")], out).into_response()
}

/// Edge endpoints: push batches, sync a worktree's index (manifest, then missing files), go on as
/// the machine this one was before it joined again.
async fn edge_call(AxState(c): AxState<St>, Path((ws, what)): Path<(String, String)>, Query(q): Query<HashMap<String, String>>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let (e, info) = match gate(&c, &ws, &headers, &q) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let edge = info.name.clone();
    if what == "continue" {
        let (Some((new, _)), Some(old)) = (bearer(&headers, &ws), body["token"].as_str()) else { return deny(StatusCode::BAD_REQUEST, "missing 'token'") };
        let r = c.with_accounts(|acc| acc.continue_token(&ws, &new, old));
        c.forget_credentials();
        return match r {
            Ok(name) => Json(json!({"ok": true, "result": {"name": name}})).into_response(),
            Err(m) => deny(StatusCode::BAD_REQUEST, &m),
        };
    }
    let mut body = body;
    // a push that can be read fails only on this side (storage, another server taking over): the
    // edge keeps its batches and sends them again
    let failed = if what == "push" && body["batches"].is_array() { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::BAD_REQUEST };
    // a session family belongs to one token, an edge's as a hook's: a session this machine names
    // after another token's is not taken in, and counts as refused
    let dropped = if what == "push" { family_filter(&c, &ws, &edge, &mut body) } else { 0 };
    let res = tokio::task::spawn_blocking(move || match what.as_str() {
        "push" => crate::edge::push(&e, &edge, &body).map(|mut v| {
            if dropped > 0 {
                v["refused"] = json!(v["refused"].as_u64().unwrap_or(0) + dropped as u64);
            }
            // the agents this machine introduced belong to the person who connected it
            if let (Some(o), Some(n)) = (&info.owner, &info.owner_name) {
                let fresh: Vec<Body> = v["seen"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).filter(|a| e.read(|s| s.agents.get(*a).map(|x| x.owner.as_deref() != Some(o)).unwrap_or(false))).map(|a| Body::AgentOwner { agent: a.to_string(), owner: o.clone(), owner_name: n.clone() }).collect();
                if !fresh.is_empty() {
                    let _ = e.commit("system", None, fresh);
                }
            }
            v
        }),
        "manifest" => crate::edge::manifest(&e, &edge, &body),
        "files" => crate::edge::files(&e, &edge, &body),
        _ => Err("unknown edge call".to_string()),
    })
    .await;
    match res {
        Ok(Ok(v)) => Json(json!({"ok": true, "result": v})).into_response(),
        Ok(Err(m)) => deny(failed, &m),
        Err(_) => deny(StatusCode::INTERNAL_SERVER_ERROR, "panic"),
    }
}

/// The dashboard trades its link token (from the URL fragment, which browsers never send to the
/// server) for an HttpOnly cookie scoped to this workspace.
async fn session(AxState(c): AxState<St>, Path(ws): Path<String>, headers: HeaderMap) -> Response {
    let Some(tok) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).map(|s| s.trim().to_string()) else {
        return deny(StatusCode::UNAUTHORIZED, "missing token");
    };
    match tokio::task::block_in_place(|| c.auth(&tok)) {
        Some(info) if info.workspace == ws => {
            let secure = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) == Some("https") || std::env::var("STATE_COOKIE_SECURE").is_ok();
            let cookie = format!("{}={}; HttpOnly; SameSite=Strict; Path=/w/{}/; Max-Age=2592000{}", cookie_name(&ws), tok, ws, if secure { "; Secure" } else { "" });
            ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true, "role": info.role, "name": info.name}))).into_response()
        }
        _ => deny(StatusCode::UNAUTHORIZED, "invalid token"),
    }
}

/// Sign out of a workspace opened through a link: this browser forgets the link's token.
async fn end_session(Path(ws): Path<String>, headers: HeaderMap) -> Response {
    if headers.get("x-state").is_none() {
        return deny(StatusCode::FORBIDDEN, "missing x-state header");
    }
    // the id goes into a header: only ids a workspace can have
    if !ws.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') {
        return deny(StatusCode::NOT_FOUND, "no such workspace");
    }
    let cookie = format!("{}=; HttpOnly; SameSite=Strict; Path=/w/{}/; Max-Age=0{}", cookie_name(&ws), ws, secure(&headers));
    ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true}))).into_response()
}

async fn stream(AxState(c): AxState<St>, Path(ws): Path<String>, Query(q): Query<HashMap<String, String>>, headers: HeaderMap) -> Response {
    match tokio::task::block_in_place(|| gate_sync(&c, &ws, &headers, &q, true)) {
        Ok((e, _)) => crate::api::sse(e).into_response(),
        Err(r) => r,
    }
}

/// Remote MCP (stateless JSON-RPC over HTTP POST) for agents that cannot run a local daemon.
/// The agent's identity is its token's name plus `X-State-Kind` (claude, codex, …).
async fn mcp(AxState(c): AxState<St>, Path(ws): Path<String>, Query(q): Query<HashMap<String, String>>, headers: HeaderMap, Json(msg): Json<Value>) -> Response {
    let (e, info) = match gate(&c, &ws, &headers, &q) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let kind = headers.get("x-state-kind").and_then(|v| v.to_str().ok()).unwrap_or("agent").to_string();
    if !crate::callers::is_kind(&kind) {
        return deny(StatusCode::BAD_REQUEST, "unknown agent kind");
    }
    let operator = info.role != "agent";
    let res = tokio::task::spawn_blocking(move || {
        let agent = if operator {
            format!("human via {}", info.name)
        } else {
            let (id, _, bodies) = crate::hooks::ensure_agent(&e, &kind, &format!("remote:{}", info.name), "");
            if c.bind_agent(&e, &ws, &info.name, &id).is_err() {
                return Some(json!({"jsonrpc": "2.0", "id": msg["id"].clone(), "error": {"code": -32001, "message": "this agent belongs to another token"}}));
            }
            let _ = e.commit(&id, None, bodies);
            c.own(&e, &info, &id);
            id
        };
        let ctx = crate::mcp::Ctx { kind: if operator { "human".into() } else { kind }, cwd: String::new(), process: None, agent: Some(agent), operator, channel: false };
        let call = |m: &str, mut p: Value, _ms: u64| {
            c.authorize(&e, &ws, &info, m, &mut p)?;
            // a remote long-poll must not hold a server thread for long
            if m == "state.wait" {
                p["timeout_s"] = json!(p["timeout_s"].as_u64().unwrap_or(10).min(10));
            }
            crate::rpc::call(&e, m, &p)
        };
        crate::mcp::handle_message(&msg, &ctx, &call)
    })
    .await
    .unwrap_or(None);
    match res {
        Some(v) => Json(v).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

/// Hosted sign-up: create a workspace and return its admin token. Off unless the server sets
/// STATE_SIGNUP=open, or the caller presents STATE_ADMIN_KEY.
async fn create_workspace(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let open = std::env::var("STATE_SIGNUP").map(|v| v == "open").unwrap_or(false);
    let key_ok = std::env::var("STATE_ADMIN_KEY").ok().filter(|k| k.len() >= 16).map(|k| headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {k}"))).unwrap_or(false);
    if !open && !key_ok {
        return deny(StatusCode::FORBIDDEN, "sign-up is closed on this server");
    }
    let name = body["name"].as_str().unwrap_or("workspace").chars().take(60).collect::<String>();
    match c.with_accounts(|acc| acc.create_workspace(&name)) {
        Ok((id, token)) => Json(json!({"ok": true, "result": {"workspace": id, "token": token, "dashboard": format!("/w/{id}/#token={token}")}})).into_response(),
        Err(m) => deny(StatusCode::BAD_REQUEST, &m),
    }
}

// ---------------------------------------------------------------- people

fn base_url(headers: &HeaderMap) -> String {
    if let Ok(u) = std::env::var("STATE_PUBLIC_URL") {
        return u.trim_end_matches('/').to_string();
    }
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("localhost:8080");
    let proto = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()).unwrap_or("http");
    format!("{proto}://{host}")
}

fn page(c: &Cloud, headers: &HeaderMap, html: &str) -> Html<String> {
    let cfg = json!({"firebase": c.firebase, "base": base_url(headers)});
    Html(html.replace("/*STATE_CONFIG*/null", &cfg.to_string()))
}

fn secure(headers: &HeaderMap) -> &'static str {
    if headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) == Some("https") || std::env::var("STATE_COOKIE_SECURE").is_ok() {
        "; Secure"
    } else {
        ""
    }
}

/// The signed-in person (session cookie + the X-State header that proves it is our page).
fn person(c: &Cloud, headers: &HeaderMap) -> Result<(String, crate::auth::Person), Response> {
    if headers.get("x-state").is_none() {
        return Err(deny(StatusCode::FORBIDDEN, "missing x-state header"));
    }
    let Some(sess) = cookie(headers, SESSION) else { return Err(deny(StatusCode::UNAUTHORIZED, "not signed in")) };
    match c.with_accounts(|acc| acc.session(&sess)) {
        Some(p) => Ok((sess, p)),
        None => Err(deny(StatusCode::UNAUTHORIZED, "not signed in")),
    }
}

async fn sign_in(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let Some(fb) = c.firebase.clone() else { return deny(StatusCode::NOT_FOUND, "sign-in is not enabled on this server") };
    let id_token = body["id_token"].as_str().unwrap_or("").to_string();
    let c2 = c.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<(crate::auth::Person, String), String> {
        let p = crate::auth::verify(&fb, &id_token)?;
        let mut acc = c2.accounts.lock().unwrap();
        acc.upsert_user(&p)?;
        let sess = acc.new_session(&p.uid)?;
        Ok((p, sess))
    })
    .await;
    match res {
        Ok(Ok((p, sess))) => {
            let cookie = format!("{SESSION}={sess}; HttpOnly; SameSite=Lax; Path=/; Max-Age=2592000{}", secure(&headers));
            ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true, "user": {"email": p.email, "name": p.name}}))).into_response()
        }
        Ok(Err(m)) => deny(StatusCode::UNAUTHORIZED, &m),
        Err(_) => deny(StatusCode::INTERNAL_SERVER_ERROR, "panic"),
    }
}

async fn sign_out(AxState(c): AxState<St>, headers: HeaderMap) -> Response {
    if let Some(sess) = cookie(&headers, SESSION) {
        c.with_accounts(|acc| acc.drop_session(&sess));
        c.forget_session(&sess);
    }
    let cookie = format!("{SESSION}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0{}", secure(&headers));
    ([(header::SET_COOKIE, cookie)], Json(json!({"ok": true}))).into_response()
}

async fn me(AxState(c): AxState<St>, headers: HeaderMap) -> Response {
    let (_, p) = match person(&c, &headers) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let ws = c.with_accounts(|acc| acc.workspaces_of(&p.uid));
    Json(json!({"ok": true, "user": {"email": p.email, "name": p.name}, "workspaces": ws.iter().map(|(id, name, role)| json!({"id": id, "name": name, "role": role})).collect::<Vec<_>>()})).into_response()
}

async fn my_workspace(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let (_, p) = match person(&c, &headers) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let name: String = body["name"].as_str().unwrap_or("").trim().chars().take(60).collect();
    if name.is_empty() {
        return deny(StatusCode::BAD_REQUEST, "give the workspace a name");
    }
    let r = tokio::task::block_in_place(|| {
        let mut acc = c.accounts.lock().unwrap();
        if acc.workspaces_of(&p.uid).len() >= 20 {
            return Err("you already have 20 workspaces".to_string());
        }
        let (id, _admin) = acc.create_workspace(&name)?;
        acc.add_member(&id, &p.uid, "admin")?;
        Ok(id)
    });
    match r {
        Ok(id) => Json(json!({"ok": true, "id": id})).into_response(),
        Err(m) => deny(StatusCode::BAD_REQUEST, &m),
    }
}

/// A one-line command that connects a machine to a workspace the person runs.
async fn connect_machine(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let (_, p) = match person(&c, &headers) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let ws = body["ws"].as_str().unwrap_or("").to_string();
    let machine = crate::model::slug_kind(body["name"].as_str().unwrap_or("machine"));
    let base = base_url(&headers);
    let r = tokio::task::block_in_place(|| {
        let mut acc = c.accounts.lock().unwrap();
        match acc.role_of(&ws, &p.uid).as_deref() {
            Some("admin") | Some("operator") => acc.create_token_for(&ws, &machine, "operator", Some(&p.uid)),
            _ => Err("you are not an operator of this workspace".into()),
        }
    });
    match r {
        Ok(t) => Json(json!({"ok": true, "command": format!("state join {base}/w/{ws}#token={t}")})).into_response(),
        Err(m) => deny(StatusCode::FORBIDDEN, &m),
    }
}

// ---------------------------------------------------------------- device login (`state login`)

async fn device_start(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if c.firebase.is_none() {
        return deny(StatusCode::NOT_FOUND, "sign-in is not enabled on this server: use `state join <workspace link>`");
    }
    let name = crate::model::slug_kind(body["name"].as_str().unwrap_or("machine"));
    match c.with_accounts(|acc| acc.device_start(&name)) {
        Ok((device, code)) => Json(json!({"ok": true, "device_code": device, "user_code": code, "verify_url": format!("{}/device?code={code}", base_url(&headers)), "interval": 2, "expires_in": 600})).into_response(),
        Err(m) => deny(StatusCode::INTERNAL_SERVER_ERROR, &m),
    }
}

async fn device_poll(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let device = body["device_code"].as_str().unwrap_or("").to_string();
    match c.with_accounts(|acc| acc.device_poll(&device)) {
        None => deny(StatusCode::GONE, "this login expired: run `state login` again"),
        Some(None) => Json(json!({"ok": true, "status": "pending"})).into_response(),
        Some(Some((ws, token))) => Json(json!({"ok": true, "status": "approved", "workspace": ws, "token": token, "upstream": format!("{}/w/{ws}", base_url(&headers))})).into_response(),
    }
}

async fn device_info(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if let Err(r) = person(&c, &headers) {
        return r;
    }
    let code = body["user_code"].as_str().unwrap_or("").to_string();
    match c.with_accounts(|acc| acc.device_name(&code)) {
        Some(name) => Json(json!({"ok": true, "name": name})).into_response(),
        None => deny(StatusCode::NOT_FOUND, "this code is unknown or expired"),
    }
}

async fn device_approve(AxState(c): AxState<St>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let (_, p) = match person(&c, &headers) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let (code, ws) = (body["user_code"].as_str().unwrap_or("").to_string(), body["ws"].as_str().unwrap_or("").to_string());
    let r = tokio::task::block_in_place(|| {
        let mut acc = c.accounts.lock().unwrap();
        let name = acc.device_name(&code).ok_or("this code is unknown or expired")?;
        match acc.role_of(&ws, &p.uid).as_deref() {
            Some("admin") | Some("operator") => {}
            _ => return Err("you are not an operator of this workspace".to_string()),
        }
        let token = acc.create_token_for(&ws, &name, "operator", Some(&p.uid))?;
        if acc.device_approve(&code, &ws, &token) {
            Ok(name)
        } else {
            Err("this code is unknown or expired".into())
        }
    });
    match r {
        Ok(name) => Json(json!({"ok": true, "name": name})).into_response(),
        Err(m) => deny(StatusCode::BAD_REQUEST, &m),
    }
}

// ---------------------------------------------------------------- install and agent-readable pages

const INSTALL: &str = include_str!("../web/install.sh");
const LLMS: &str = include_str!("../web/llms.txt");

fn text(body: String, ctype: &'static str) -> Response {
    ([(header::CONTENT_TYPE, ctype), (header::CACHE_CONTROL, "public, max-age=300")], body).into_response()
}

/// Prebuilt binaries shipped in the image (STATE_DIST, default /opt/state/dist/<platform>/<name>).
async fn download(Path(file): Path<String>) -> Response {
    let dir = std::env::var("STATE_DIST").unwrap_or_else(|_| "/opt/state/dist".into());
    // the checksums install.sh verifies these downloads against
    if file == "SHA256SUMS" {
        let sums = tokio::task::spawn_blocking(move || {
            let mut out = String::new();
            for p in ["linux-x86_64", "linux-arm64", "darwin-arm64", "darwin-x86_64"] {
                for b in ["state", "state-hook"] {
                    if let Ok(bytes) = std::fs::read(std::path::Path::new(&dir).join(p).join(b)) {
                        let d = Sha256::digest(&bytes);
                        out.push_str(&format!("{}  {b}-{p}\n", d.iter().map(|x| format!("{x:02x}")).collect::<String>()));
                    }
                }
            }
            out
        })
        .await
        .unwrap_or_default();
        return ([(header::CONTENT_TYPE, "text/plain; charset=utf-8"), (header::CACHE_CONTROL, "public, max-age=300")], sums).into_response();
    }
    let ok = ["state", "state-hook"].iter().any(|b| ["linux-x86_64", "linux-arm64", "darwin-arm64", "darwin-x86_64"].iter().any(|p| file == format!("{b}-{p}")));
    if !ok {
        return deny(StatusCode::NOT_FOUND, "no such download");
    }
    let (name, plat) = if let Some(p) = file.strip_prefix("state-hook-") { ("state-hook", p) } else { ("state", file.trim_start_matches("state-")) };
    let path = std::path::Path::new(&dir).join(plat).join(name);
    match tokio::task::spawn_blocking(move || std::fs::read(path)).await.unwrap_or_else(|_| Err(std::io::Error::other("panic"))) {
        Ok(bytes) => ([(header::CONTENT_TYPE, "application/octet-stream"), (header::CACHE_CONTROL, "public, max-age=300")], bytes).into_response(),
        Err(_) => deny(StatusCode::NOT_FOUND, "this build is not available on this server"),
    }
}

/// One workspace's health, in the shape of the local `/v1/health` (spec HTTP-6), for a token of it.
async fn ws_health(AxState(c): AxState<St>, Path(ws): Path<String>, Query(q): Query<HashMap<String, String>>, headers: HeaderMap) -> Response {
    match tokio::task::block_in_place(|| gate_sync(&c, &ws, &headers, &q, true)) {
        Ok((e, _)) => Json(json!({"ok": true, "protocol": crate::api::PROTOCOL, "version": e.durable_seq(), "skipped_events": e.skipped, "failed_steps": e.metrics.failed_steps.load(std::sync::atomic::Ordering::Relaxed)})).into_response(),
        Err(r) => r,
    }
}

/// The server's health, across workspaces (for its operators; spec HTTP-6 deprecates it as the
/// protocol's health in favour of `/w/<ws>/v1/health`).
async fn health(AxState(c): AxState<St>) -> Json<Value> {
    let open = c.open_engines();
    let skipped: usize = open.iter().map(|e| e.skipped).sum();
    Json(json!({"ok": true, "protocol": crate::api::PROTOCOL, "workspaces_open": open.len(), "skipped_events": skipped, "storage": if c.db_url.is_some() { "postgres" } else { "sqlite" }}))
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
        .route("/w/:ws/", get(|| async { Html(crate::api::INDEX) }))
        .route("/w/:ws", get(|| async { Html(crate::api::INDEX) }))
        .route("/w/:ws/v1/rpc", post(rpc))
        .route("/w/:ws/v1/hook/:kind", post(hook))
        .route("/w/:ws/v1/edge/:what", post(edge_call).layer(axum::extract::DefaultBodyLimit::max(16 << 20)))
        .route("/w/:ws/v1/session", post(session).delete(end_session))
        .route("/w/:ws/v1/stream", get(stream))
        .route("/w/:ws/v1/health", get(ws_health))
        .route("/w/:ws/mcp", post(mcp))
        .layer(axum::middleware::from_fn_with_state(c.clone(), limit))
        .with_state(c)
}

/// The client's address as the proxy in front of us saw it (the last X-Forwarded-For hop: one
/// the client cannot forge), or "direct".
fn client_addr(headers: &HeaderMap) -> String {
    headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()).and_then(|v| v.rsplit(',').next()).map(|v| v.trim().to_string()).unwrap_or_else(|| "direct".into())
}

/// Request budgets. A credential (token, session) gets `STATE_RATE_PER_S` requests a second
/// (default 200) with bursts of ten seconds' worth; anonymous writes (sign-up, sign-in, device
/// login) get 1 a second per address with bursts of 20. Pages and docs are not limited.
async fn limit(AxState(c): AxState<St>, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let h = req.headers();
    let rate = crate::settings::number("STATE_RATE_PER_S", 200.0);
    let cred = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).map(|v| format!("t:{}", &hash(v)[..16])).or_else(|| cookie(h, SESSION).map(|v| format!("s:{}", &hash(&v)[..16])));
    let ok = match cred {
        Some(k) => c.spend(&k, rate, rate * 10.0),
        None if req.method() == axum::http::Method::POST => c.spend(&format!("ip:{}", client_addr(h)), 1.0, 20.0),
        None => true,
    };
    if !ok {
        let mut r = deny(StatusCode::TOO_MANY_REQUESTS, "too many requests: slow down");
        r.headers_mut().insert(header::RETRY_AFTER, axum::http::HeaderValue::from_static("1"));
        return r;
    }
    next.run(req).await
}
