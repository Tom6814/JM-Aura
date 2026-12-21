use crate::{
    admin::{admin_audit, admin_auth, csrf_for, hidden, ip_hash, ip_key, no_store, valid_key},
    api::AppState,
    state::random_b64,
    util::{arr, errst, i, now, ok, s},
};
use axum::{
    extract::{ConnectInfo, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use once_cell::sync::Lazy;
use serde_json::{json, Value};
use std::{net::SocketAddr, time::Duration};

const POLLS_FILE: &str = "polls.json";
const MAX_TITLE_CHARS: usize = 100;
const MAX_DESC_CHARS: usize = 5_000;
const MAX_OPTION_CHARS: usize = 120;
const MAX_OPTIONS: usize = 12;

static VOTE_HITS: Lazy<moka::sync::Cache<String, Vec<i64>>> = Lazy::new(|| {
    moka::sync::Cache::builder()
        .max_capacity(20_000)
        .time_to_live(Duration::from_secs(300))
        .build()
});

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn default_doc() -> Value {
    json!({"v":1,"polls":{}})
}

fn normalize(x: &str) -> String {
    x.replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_string()
}

fn voter_key(poll_id: &str, identity: &str) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(
        format!("jm-aura-poll-v1\0{poll_id}\0{identity}").as_bytes(),
    ))
}

fn ip_from(h: &HeaderMap, addr: SocketAddr) -> String {
    h.get("x-forwarded-for")
        .and_then(|x| x.to_str().ok())
        .and_then(|x| x.split(',').next())
        .map(str::trim)
        .filter(|x| !x.is_empty() && x.len() <= 64)
        .map(str::to_string)
        .unwrap_or_else(|| ip_key(addr))
}

fn vote_rate_allow(key: &str) -> bool {
    let cutoff = now() - 60;
    let mut hits = VOTE_HITS.get(key).unwrap_or_default();
    hits.retain(|x| *x > cutoff);
    let allowed = hits.len() < 20;
    if allowed {
        hits.push(now());
        VOTE_HITS.insert(key.to_string(), hits);
    } else {
        VOTE_HITS.insert(key.to_string(), hits);
    }
    allowed
}

fn option_ids(poll: &Value) -> Vec<String> {
    arr(poll.get("options"))
        .iter()
        .map(|x| s(x.get("id")))
        .filter(|x| !x.is_empty())
        .collect()
}

fn is_open(poll: &Value) -> bool {
    poll.get("enabled")
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
        && {
            let end = i(poll.get("ends_at"));
            end <= 0 || end > now_ms()
        }
}

fn public_poll(poll: &Value) -> Value {
    let counts = poll
        .get("votes")
        .and_then(|x| x.as_object())
        .cloned()
        .unwrap_or_default();
    let options = arr(poll.get("options"))
        .iter()
        .map(|x| {
            let id = s(x.get("id"));
            json!({
                "id": id,
                "text": s(x.get("text")),
                "votes": counts.get(&id).and_then(|v| v.as_i64()).unwrap_or(0),
            })
        })
        .collect::<Vec<_>>();
    let total_voters = poll
        .get("voters")
        .and_then(|x| x.as_object())
        .map(|x| x.len())
        .unwrap_or(0);
    let out = json!({
        "id": s(poll.get("id")),
        "title": s(poll.get("title")),
        "description": s(poll.get("description")),
        "options": options,
        "multiple": poll.get("multiple").and_then(|x| x.as_bool()).unwrap_or(false),
        "max_choices": i(poll.get("max_choices")).max(1),
        "experimental": poll.get("experimental").and_then(|x| x.as_bool()).unwrap_or(true),
        "enabled": poll.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false),
        "open": is_open(poll),
        "created_at": i(poll.get("created_at")),
        "updated_at": i(poll.get("updated_at")),
        "ends_at": i(poll.get("ends_at")),
        "total_voters": total_voters,
    });

    out
}

fn sorted_public_polls(doc: &Value, include_disabled: bool) -> Vec<Value> {
    let mut rows = doc
        .get("polls")
        .and_then(|x| x.as_object())
        .cloned()
        .unwrap_or_default()
        .into_values()
        .filter(|x| x.is_object())
        .filter(|x| include_disabled || x.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false))
        .map(|x| public_poll(&x))
        .collect::<Vec<_>>();
    rows.sort_by_key(|x| -(x.get("created_at").and_then(|v| v.as_i64()).unwrap_or(0)));
    rows.truncate(50);
    rows
}

fn invalidate_poll(id: &str) {
    crate::api::packed_invalidate("polls:list");
    crate::api::packed_invalidate(&format!("polls:detail:{id}"));
}

fn error(status: StatusCode, msg: &str) -> Response {
    no_store((status, Json(errst(1002, msg))).into_response())
}

pub async fn polls_list(State(st): State<AppState>, h: HeaderMap) -> Response {
    if let Some(r) = crate::api::packed_lookup("polls:list", &h) {
        return r;
    }
    let doc = st.store.doc(POLLS_FILE);
    crate::api::packed_json(
        "polls:list".into(),
        10,
        &h,
        json!({"polls":sorted_public_polls(&doc,false)}),
    )
}

pub async fn poll_get(
    State(st): State<AppState>,
    Path(id): Path<String>,
    h: HeaderMap,
) -> Response {
    if !valid_key(&id) {
        return hidden();
    }
    let key = format!("polls:detail:{id}");
    if let Some(r) = crate::api::packed_lookup(&key, &h) {
        return r;
    }
    let doc = st.store.doc(POLLS_FILE);
    let poll = doc
        .pointer(&format!("/polls/{id}"))
        .cloned()
        .unwrap_or(Value::Null);
    if !poll
        .get("enabled")
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
    {
        return hidden();
    }
    crate::api::packed_json(key, 10, &h, json!({"poll":public_poll(&poll)}))
}

fn my_vote(poll: &Value, identity: &str) -> Value {
    let key = voter_key(&s(poll.get("id")), identity);
    let vote = poll
        .pointer(&format!("/voters/{key}"))
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "options": arr(vote.get("options")).iter().map(|x| s(Some(x))).collect::<Vec<_>>(),
        "voted_at": i(vote.get("at")),
    })
}

pub async fn poll_mine(
    State(st): State<AppState>,
    Extension(id): Extension<crate::api::Identity>,
    Path(pid): Path<String>,
) -> Response {
    if !valid_key(&pid) {
        return hidden();
    }
    let doc = st.store.doc(POLLS_FILE);
    let poll = doc
        .pointer(&format!("/polls/{pid}"))
        .cloned()
        .unwrap_or(Value::Null);
    if !poll
        .get("enabled")
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
    {
        return hidden();
    }
    let mut r = Json(ok(json!({"vote":my_vote(&poll,&id.user)}))).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn clean_choice_ids(
    input: &Value,
    valid: &[String],
    multiple: bool,
    max_choices: usize,
) -> Result<Vec<String>, String> {
    let mut raw = arr(input.get("option_ids"))
        .iter()
        .map(|x| s(Some(x)))
        .collect::<Vec<_>>();
    let one = s(input.get("option_id"));
    if raw.is_empty() && !one.is_empty() {
        raw.push(one);
    }
    let mut out = Vec::new();
    for id in raw {
        if !valid.iter().any(|x| x == &id) {
            return Err("投票选项不存在".into());
        }
        if !out.contains(&id) {
            out.push(id);
        }
    }
    if out.is_empty() {
        return Err("请选择一个选项".into());
    }
    let limit = if multiple {
        max_choices.max(1).min(valid.len())
    } else {
        1
    };
    if out.len() > limit {
        return Err(if multiple {
            format!("最多只能选择 {limit} 项")
        } else {
            "此投票只能单选".into()
        });
    }
    Ok(out)
}

pub async fn poll_vote(
    State(st): State<AppState>,
    Extension(id): Extension<crate::api::Identity>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(pid): Path<String>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !valid_key(&pid) || id.user.is_empty() || id.user == "anon" {
        return hidden();
    }
    let ip = ip_from(&h, addr);
    let rate_key = ip.clone();
    if !vote_rate_allow(&rate_key) {
        return error(StatusCode::TOO_MANY_REQUESTS, "投票操作太频繁，请稍后再试");
    }
    let result: Result<(Value, Vec<String>), String> =
        st.store.update(POLLS_FILE, default_doc(), false, |doc| {
            if !doc.is_object() {
                *doc = default_doc();
            }
            let Some(poll) = doc
                .get_mut("polls")
                .and_then(|x| x.as_object_mut())
                .and_then(|x| x.get_mut(&pid))
            else {
                return Err("投票不存在或已关闭".into());
            };
            if !is_open(poll) {
                return Err("投票不存在或已关闭".into());
            }
            let valid = option_ids(poll);
            let multiple = poll
                .get("multiple")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            let max_choices = i(poll.get("max_choices")).max(1) as usize;
            let chosen = clean_choice_ids(&body, &valid, multiple, max_choices)?;
            let key = voter_key(&pid, &id.user);
            let previous = poll
                .pointer(&format!("/voters/{key}/options"))
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|x| s(Some(x)))
                .collect::<Vec<_>>();
            if !poll.get("votes").map(|x| x.is_object()).unwrap_or(false) {
                poll.as_object_mut()
                    .unwrap()
                    .insert("votes".into(), json!({}));
            }
            if !poll.get("voters").map(|x| x.is_object()).unwrap_or(false) {
                poll.as_object_mut()
                    .unwrap()
                    .insert("voters".into(), json!({}));
            }
            {
                let votes = poll.get_mut("votes").unwrap().as_object_mut().unwrap();
                for old in &previous {
                    if !chosen.contains(old) {
                        if let Some(v) = votes.get_mut(old).and_then(|x| x.as_i64()) {
                            votes.insert(old.clone(), json!((v - 1).max(0)));
                        }
                    }
                }
                for new in &chosen {
                    if !previous.contains(new) {
                        let cur = votes.get(new).and_then(|x| x.as_i64()).unwrap_or(0);
                        votes.insert(new.clone(), json!(cur + 1));
                    }
                }
            }
            let at = now_ms();
            poll.get_mut("voters")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert(key, json!({"options":chosen,"at":at}));
            poll.as_object_mut()
                .unwrap()
                .insert("updated_at".into(), json!(at));
            Ok((public_poll(poll), chosen))
        });
    match result {
        Ok((poll, chosen)) => {
            invalidate_poll(&pid);
            let mut r = Json(ok(
                json!({"poll":poll,"vote":{"options":chosen,"voted_at":now_ms()}}),
            ))
            .into_response();
            r.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            r
        }
        Err(msg) => error(StatusCode::BAD_REQUEST, &msg),
    }
}

pub async fn poll_unvote(
    State(st): State<AppState>,
    Extension(id): Extension<crate::api::Identity>,
    Path(pid): Path<String>,
) -> Response {
    if !valid_key(&pid) || id.user.is_empty() || id.user == "anon" {
        return hidden();
    }
    let removed = st.store.update(POLLS_FILE, default_doc(), false, |doc| {
        let Some(poll) = doc
            .get_mut("polls")
            .and_then(|x| x.as_object_mut())
            .and_then(|x| x.get_mut(&pid))
        else {
            return false;
        };
        let key = voter_key(&pid, &id.user);
        let previous = poll
            .pointer(&format!("/voters/{key}/options"))
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|x| s(Some(x)))
            .collect::<Vec<_>>();
        let existed = poll
            .get_mut("voters")
            .and_then(|x| x.as_object_mut())
            .map(|x| x.remove(&key).is_some())
            .unwrap_or(false);
        if existed {
            if let Some(votes) = poll.get_mut("votes").and_then(|x| x.as_object_mut()) {
                for old in previous {
                    if let Some(v) = votes.get_mut(&old).and_then(|x| x.as_i64()) {
                        votes.insert(old, json!((v - 1).max(0)));
                    }
                }
            }
            poll.as_object_mut()
                .unwrap()
                .insert("updated_at".into(), json!(now_ms()));
        }
        existed
    });
    if removed {
        invalidate_poll(&pid);
    }
    let poll = st
        .store
        .doc(POLLS_FILE)
        .pointer(&format!("/polls/{pid}"))
        .cloned()
        .unwrap_or(Value::Null);
    let poll_json = if poll.is_object() {
        public_poll(&poll)
    } else {
        Value::Null
    };
    let mut r = Json(ok(json!({"deleted":removed,"poll":poll_json}))).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn recompute_counts(poll: &mut Value) {
    let valid = option_ids(poll);
    let mut counts = serde_json::Map::new();
    for id in &valid {
        counts.insert(id.clone(), json!(0));
    }
    if let Some(voters) = poll.get("voters").and_then(|x| x.as_object()) {
        for (_, vote) in voters {
            for opt in arr(vote.get("options")).iter().map(|x| s(Some(x))) {
                if valid.contains(&opt) {
                    let cur = counts.get(&opt).and_then(|x| x.as_i64()).unwrap_or(0);
                    counts.insert(opt, json!(cur + 1));
                }
            }
        }
    }
    poll.as_object_mut()
        .unwrap()
        .insert("votes".into(), Value::Object(counts));
}

fn clean_options(input: &Value, existing: Option<&Value>) -> Result<Vec<Value>, String> {
    let old_options = existing.map(|x| arr(x.get("options"))).unwrap_or_default();
    let raw = arr(input.get("options"));
    if raw.len() < 2 || raw.len() > MAX_OPTIONS {
        return Err(format!("投票需要 2-{MAX_OPTIONS} 个选项"));
    }
    let mut out = Vec::new();
    for (idx, item) in raw.iter().enumerate() {
        let text = normalize(&if item.is_string() {
            s(Some(item))
        } else {
            s(item.get("text"))
        });
        if text.is_empty() {
            return Err("选项不能为空".into());
        }
        if text.chars().count() > MAX_OPTION_CHARS {
            return Err("单个选项过长".into());
        }
        let supplied = if item.is_string() {
            String::new()
        } else {
            s(item.get("id"))
        };
        let old_id = old_options
            .get(idx)
            .map(|x| s(x.get("id")))
            .unwrap_or_default();
        let id = if valid_key(&supplied) {
            supplied
        } else if !old_id.is_empty() {
            old_id
        } else {
            format!("o{}", idx + 1)
        };
        if out.iter().any(|x: &Value| s(x.get("id")) == id) {
            return Err("选项 id 重复".into());
        }
        out.push(json!({"id":id,"text":text}));
    }
    Ok(out)
}

fn clean_poll(input: &Value, existing: Option<&Value>) -> Result<(String, Value), String> {
    let mut id = s(input.get("id")).trim().to_string();
    if id.is_empty() && existing.is_none() {
        id = format!(
            "p{}",
            random_b64(6)
                .replace('_', "-")
                .trim_matches('-')
                .to_ascii_lowercase()
        );
    }
    if !valid_key(&id) {
        return Err("投票 id 只能包含 2-32 位字母、数字、_ 或 -".into());
    }
    let title = normalize(&s(input.get("title")));
    if title.chars().count() < 2 || title.chars().count() > MAX_TITLE_CHARS {
        return Err("投票标题需要 2-100 字".into());
    }
    let description = normalize(&s(input.get("description")));
    if description.chars().count() > MAX_DESC_CHARS {
        return Err("投票说明过长".into());
    }
    let options = clean_options(input, existing)?;
    let multiple = input
        .get("multiple")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    let max_choices = if multiple {
        i(input.get("max_choices")).max(1).min(options.len() as i64)
    } else {
        1
    };
    let ends_at = i(input.get("ends_at")).max(0);
    let enabled = input
        .get("enabled")
        .and_then(|x| x.as_bool())
        .unwrap_or(true);
    let t = now_ms();
    let created = existing
        .map(|x| i(x.get("created_at")))
        .filter(|x| *x > 0)
        .unwrap_or(t);
    let mut poll = json!({
        "id": id,
        "title": title,
        "description": description,
        "options": options,
        "multiple": multiple,
        "max_choices": max_choices,
        "experimental": true,
        "enabled": enabled,
        "created_at": created,
        "updated_at": t,
        "ends_at": ends_at,
        "votes": existing.and_then(|x| x.get("votes").cloned()).unwrap_or(Value::Null),
        "voters": existing.and_then(|x| x.get("voters").cloned()).unwrap_or_else(|| json!({})),
    });
    if poll.get("votes").map(|x| x.is_null()).unwrap_or(true) {
        poll.as_object_mut()
            .unwrap()
            .insert("votes".into(), json!({}));
    }
    if poll.get("voters").map(|x| x.is_null()).unwrap_or(true) {
        poll.as_object_mut()
            .unwrap()
            .insert("voters".into(), json!({}));
    }
    recompute_counts(&mut poll);
    Ok((s(poll.get("id")), poll))
}

pub async fn sw_polls_list(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> Response {
    let ip = ip_key(addr);
    let Some(auth) = admin_auth(&h, false, &ip) else {
        return hidden();
    };
    let doc = st.store.doc(POLLS_FILE);
    no_store(
        Json(ok(
            json!({"polls":sorted_public_polls(&doc,true),"csrf":csrf_for(&auth)}),
        ))
        .into_response(),
    )
}

pub async fn sw_polls_save(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let ip = ip_key(addr);
    if admin_auth(&h, true, &ip).is_none() {
        return hidden();
    }
    let id0 = s(body.get("id"));
    let existing = if id0.is_empty() {
        None
    } else {
        st.store
            .doc(POLLS_FILE)
            .pointer(&format!("/polls/{id0}"))
            .cloned()
    };
    let (id, poll) = match clean_poll(&body, existing.as_ref()) {
        Ok(x) => x,
        Err(msg) => return error(StatusCode::BAD_REQUEST, &msg),
    };
    st.store.update(POLLS_FILE, default_doc(), true, |doc| {
        if !doc.is_object() {
            *doc = default_doc();
        }
        if !doc.get("polls").map(|x| x.is_object()).unwrap_or(false) {
            doc.as_object_mut()
                .unwrap()
                .insert("polls".into(), json!({}));
        }
        doc.get_mut("polls")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert(id.clone(), poll.clone());
    });
    invalidate_poll(&id);
    admin_audit(
        &st,
        &format!(
            "save_poll id={} voters={} ip={}",
            id,
            poll.get("voters")
                .and_then(|x| x.as_object())
                .map(|x| x.len())
                .unwrap_or(0),
            ip_hash(&ip)
        ),
    );
    no_store(Json(ok(json!({"poll":public_poll(&poll)}))).into_response())
}

pub async fn sw_polls_delete(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let ip = ip_key(addr);
    if admin_auth(&h, true, &ip).is_none() || !valid_key(&id) {
        return hidden();
    }
    let existed = st.store.update(POLLS_FILE, default_doc(), true, |doc| {
        doc.get_mut("polls")
            .and_then(|x| x.as_object_mut())
            .map(|x| x.remove(&id).is_some())
            .unwrap_or(false)
    });
    invalidate_poll(&id);
    if existed {
        admin_audit(&st, &format!("delete_poll id={} ip={}", id, ip_hash(&ip)));
    }
    no_store(Json(ok(json!({"deleted":existed}))).into_response())
}
