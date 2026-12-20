use super::*;

pub(super) fn filter_rule(st: &Store, user: &str, src: &str) -> Value {
    let doc = st.doc("filters.json");
    let v = doc.pointer(&format!("/users/{user}/{src}")).cloned();
    if v.is_some() {
        return v.unwrap();
    }
    if user.starts_with("g:") || user == "anon" {
        if let Some(v) = doc.pointer(&format!("/users/anon/{src}")) {
            return v.clone();
        }
    }
    json!({"words":[],"presets":{"ntr":false},"auto":[]})
}
pub(super) fn filter_view(rule: Value) -> Value {
    let mut out = rule;
    if let Some(m) = out.as_object_mut() {
        m.insert(
            "presets_meta".into(),
            json!([{"key":"ntr","label":"屏蔽 NTR（牛头人）","hint":"牛头人 / 人妻 / 出轨 / 嫖娼 / 强制 / 哥布林 等同类（中·日·英）","count":83}]),
        );
    }
    out
}

pub async fn filter_get(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
) -> Json<Value> {
    env(filter_view(filter_rule(&st.store, &id.user, &src)))
}
pub async fn filter_put(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let mut words = arr(body.get("words"))
        .iter()
        .map(|x| s(Some(x)).trim().to_string())
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>();
    words.dedup();
    words.truncate(500);
    let presets = body.get("presets").cloned().unwrap_or(json!({"ntr":false}));
    let auto = arr(filter_rule(&st.store, &id.user, &src).get("auto"));
    st.store
        .update("filters.json", json!({"v":1,"users":{}}), false, |d| {
            let root = d.as_object_mut().unwrap();
            if !root.contains_key("users") {
                root.insert("users".into(), json!({}));
            }
            let users = root.get_mut("users").unwrap().as_object_mut().unwrap();
            if !users.contains_key(&id.user) {
                users.insert(id.user.clone(), json!({}));
            }
            users
                .get_mut(&id.user)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert(
                    src.clone(),
                    json!({"words":words,"presets":presets,"auto":auto}),
                );
        });
    env(filter_view(filter_rule(&st.store, &id.user, &src)))
}
pub async fn filter_block(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Path(src): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let mut cur = filter_rule(&st.store, &id.user, &src);
    let w = s(body.get("word")).trim().to_string();
    if !w.is_empty() {
        let mut words = arr(cur.get("words"))
            .iter()
            .map(|x| s(Some(x)))
            .collect::<Vec<_>>();
        if !words.iter().any(|x| x.eq_ignore_ascii_case(&w)) {
            words.push(w.clone())
        }
        cur.as_object_mut()
            .unwrap()
            .insert("words".into(), json!(words));
        st.store
            .update("filters.json", json!({"v":1,"users":{}}), false, |d| {
                let root = d.as_object_mut().unwrap();
                if !root.contains_key("users") {
                    root.insert("users".into(), json!({}));
                }
                let users = root.get_mut("users").unwrap().as_object_mut().unwrap();
                if !users.contains_key(&id.user) {
                    users.insert(id.user.clone(), json!({}));
                }
                users
                    .get_mut(&id.user)
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .insert(src.clone(), cur.clone());
            });
    }
    env(filter_view(filter_rule(&st.store, &id.user, &src)))
}


const NTR_BASE_WORDS: &[&str] = &[
    "ntr",
    "有牛",
    "牛头人",
    "寝取",
    "寝盗",
    "ネトラレ",
    "ネトリ",
    "netora",
    "netori",
    "人妻",
    "少妇",
    "未亡人",
    "娇妻",
    "老婆",
    "ntr妻",
    "寝取妻",
    "cheating wife",
    "hitozuma",
    "出軌",
    "出轨",
    "外遇",
    "不倫",
    "浮気",
    "夫目前犯",
    "cuckold",
    "横刀夺爱",
    "略夺爱",
    "bss",
    "嫖娼",
    "嫖客",
    "娼妓",
    "妓女",
    "援交",
    "卖淫",
    "賣淫",
    "卖春",
    "買春",
    "买春",
    "滥交",
    "荡妇",
    "gangbang",
    "gang bang",
    "promiscuous",
    "强奸",
    "強姦",
    "轮奸",
    "輪姦",
    "迷奸",
    "睡奸",
    "强制",
    "强迫",
    "レイプ",
    "胁迫",
    "blackmail",
    "哥布林",
    "ゴブリン",
    "goblin",
    "オーク",
    "兽人",
    "獸人",
    "触手",
    "异种姦",
    "異種姦",
    "异种奸",
    "凌辱",
    "陵辱",
    "强暴",
    "強暴",
    "肉便器",
    "苗床",
    "托卵",
    "种付け",
    "孕ませ",
    "催眠",
    "洗脑",
    "洗腦",
    "調教",
    "调教",
    "堕落",
    "恶堕",
    "快楽堕",
    "mindbreak",
    "精神操作",
];

pub(super) fn ntr_expanded_words() -> &'static Vec<String> {
    static EXPANDED: once_cell::sync::Lazy<Vec<String>> = once_cell::sync::Lazy::new(|| {
        let mut out = Vec::new();
        for word in NTR_BASE_WORDS {
            for variant in crate::s2t::word_variants(word) {
                let variant = variant.to_lowercase();
                if !out.contains(&variant) {
                    out.push(variant);
                }
            }
        }
        out
    });
    &EXPANDED
}
pub(super) fn mask_words(rule: &Value) -> Vec<String> {
    let mut w = arr(rule.get("words"))
        .iter()
        .flat_map(|x| crate::s2t::word_variants(&s(Some(x))))
        .map(|x| x.to_lowercase())
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>();
    if rule
        .pointer("/presets/ntr")
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
    {
        w.extend(ntr_expanded_words().iter().cloned());
    }
    w.sort();
    w.dedup();
    w
}
pub(super) fn mask_compact(input: &str) -> String {
    input
        .chars()
        .filter(|c| {
            !matches!(
                c,
                ' ' | '\t' | '\n' | '\r' | '\u{3000}' | ',' | '，' | '、' | '·' | '・' | '／' | '/'
            )
        })
        .flat_map(char::to_lowercase)
        .collect()
}
pub(super) fn hit_mask(rule: &Value, parts: &[String]) -> Option<String> {
    let id = parts.first().cloned().unwrap_or_default().to_lowercase();
    if arr(rule.get("auto"))
        .iter()
        .any(|x| s(Some(x)).eq_ignore_ascii_case(&id))
    {
        return Some("auto".into());
    }
    let text = parts.join("\n").to_lowercase();
    let words = mask_words(rule);
    for w in &words {
        if !w.is_empty() && text.contains(w) {
            return Some(w.clone());
        }
    }
    let author = mask_compact(parts.get(2).map(String::as_str).unwrap_or(""));
    if !author.is_empty() {
        for w in &words {
            let compact = mask_compact(w);
            if !compact.is_empty() && author.contains(&compact) {
                return Some(w.clone());
            }
        }
    }
    None
}
pub(super) fn rule_active(rule: &Value) -> bool {
    !arr(rule.get("words")).is_empty()
        || !arr(rule.get("auto")).is_empty()
        || rule
            .pointer("/presets/ntr")
            .and_then(|x| x.as_bool())
            .unwrap_or(false)
}
pub(super) fn sanitize_comment_text(input: &str) -> String {
    static BR: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"(?i)<br\s*/?>").unwrap());
    static TAG: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"(?is)<[^>]*>").unwrap());
    static GAP: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"\n{3,}").unwrap());
    let x = BR.replace_all(input, "\n");
    let x = TAG.replace_all(&x, "");
    let x = html_escape::decode_html_entities(&x).replace("\r\n", "\n");
    let x = GAP.replace_all(&x, "\n\n");
    x.trim().to_string()
}
pub(super) fn decode_comment_base64(input: &str) -> String {
    static B64: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"^[A-Za-z0-9+/]+={0,2}$").unwrap());
    let t = input.trim();
    if t.len() < 4 || t.len() % 4 != 0 || !B64.is_match(t) {
        return input.into();
    }
    let Ok(raw) = general_purpose::STANDARD.decode(t) else {
        return input.into();
    };
    let Ok(text) = String::from_utf8(raw) else {
        return input.into();
    };
    if text.is_empty()
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        input.into()
    } else {
        text
    }
}
pub(super) fn sanitize_comment_node(v: &Value, in_reply: bool) -> Value {
    match v {
        Value::Object(m) => {
            let mut out = serde_json::Map::new();
            for (k, x) in m {
                if k == "content" {
                    if let Some(text) = x.as_str() {
                        let mut clean = sanitize_comment_text(text);
                        if in_reply {
                            clean = decode_comment_base64(&clean)
                        }
                        out.insert(k.clone(), json!(clean));
                        continue;
                    }
                }
                if k == "replys" {
                    out.insert(k.clone(), sanitize_comment_node(x, true));
                    continue;
                }
                out.insert(k.clone(), sanitize_comment_node(x, in_reply));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(
            a.iter()
                .map(|x| sanitize_comment_node(x, in_reply))
                .collect(),
        ),
        _ => v.clone(),
    }
}
pub(super) fn sanitize_comments(v: Value) -> Value {
    sanitize_comment_node(&v, false)
}
pub(super) fn filter_summaries(st: &AppState, id: &Identity, src: &str, items: Vec<Value>) -> Vec<Value> {
    let rule = filter_rule(&st.store, &id.user, src);
    if !rule_active(&rule) {
        return items;
    }
    items
        .into_iter()
        .filter(|x| {
            hit_mask(
                &rule,
                &[
                    s(x.get("comic_id").or(x.get("novel_id"))),
                    s(x.get("title")),
                    s(x.get("author")),
                    arr(x.get("tags"))
                        .iter()
                        .map(|y| s(Some(y)))
                        .collect::<Vec<_>>()
                        .join(" "),
                    s(x.get("category")),
                ],
            )
            .is_none()
        })
        .collect()
}
pub(super) fn collect_comment_texts(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            if let Some(x) = m.get("content").and_then(|x| x.as_str()) {
                let x = x.trim();
                if !x.is_empty() {
                    out.push(x.to_string());
                }
            }
            for x in m.values() {
                collect_comment_texts(x, out);
            }
        }
        Value::Array(a) => {
            for x in a {
                collect_comment_texts(x, out);
            }
        }
        _ => {}
    }
}
pub(super) fn hit_mask_text(rule: &Value, text: &str) -> Option<String> {
    let text = text.to_lowercase();
    for w in mask_words(rule) {
        if !w.is_empty() && text.contains(&w) {
            return Some(w);
        }
    }
    None
}
pub(super) async fn comment_texts_for_comic(
    st: &AppState,
    id: &Identity,
    src: &str,
    cid: &str,
) -> Vec<String> {
    static COMMENT_TEXT_CACHE: once_cell::sync::Lazy<moka::sync::Cache<String, Arc<Vec<String>>>> =
        once_cell::sync::Lazy::new(|| {
            moka::sync::Cache::builder()
                .max_capacity(2000)
                .time_to_live(std::time::Duration::from_secs(300))
                .build()
        });
    let cache_key = format!("{src}:{cid}");
    if let Some(v) = COMMENT_TEXT_CACHE.get(&cache_key) {
        return (*v).clone();
    }
    let v = if src == "bika" {
        let tok = bika_token(st, id).await;
        st.bika
            .request(
                reqwest::Method::GET,
                &format!("/comics/{cid}/comments"),
                vec![("page".into(), "1".into())],
                None,
                &tok,
            )
            .await
            .ok()
    } else {
        jm_data(
            st,
            id,
            "/forum",
            vec![
                ("mode".into(), "manhua".into()),
                ("aid".into(), cid.into()),
                ("page".into(), "1".into()),
            ],
            false,
        )
        .await
        .ok()
        .map(sanitize_comments)
    };
    let mut out = vec![];
    if let Some(v) = v {
        collect_comment_texts(&v, &mut out);
    }
    let out = out
        .into_iter()
        .map(|x| sanitize_comment_text(&x))
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>();
    COMMENT_TEXT_CACHE.insert(cache_key, Arc::new(out.clone()));
    out
}
pub(super) fn filter_add_auto(st: &Store, user: &str, src: &str, comic_id: &str) {
    if comic_id.trim().is_empty() {
        return;
    }
    st.update("filters.json", json!({"v":1,"users":{}}), false, |d| {
        let root = d.as_object_mut().unwrap();
        if !root.contains_key("users") {
            root.insert("users".into(), json!({}));
        }
        let users = root.get_mut("users").unwrap().as_object_mut().unwrap();
        if !users.contains_key(user) {
            users.insert(user.into(), json!({}));
        }
        let bucket = users.get_mut(user).unwrap().as_object_mut().unwrap();
        let mut rule = bucket
            .get(src)
            .cloned()
            .unwrap_or(json!({"words":[],"presets":{"ntr":false},"auto":[]}));
        let mut auto = arr(rule.get("auto"))
            .iter()
            .map(|x| s(Some(x)))
            .collect::<Vec<_>>();
        if !auto.iter().any(|x| x.eq_ignore_ascii_case(comic_id)) {
            auto.push(comic_id.to_string());
            auto.truncate(2000);
            rule.as_object_mut()
                .unwrap()
                .insert("auto".into(), json!(auto));
            bucket.insert(src.into(), rule);
        }
    });
}
pub(super) async fn mark_detail(st: &AppState, id: &Identity, src: &str, mut detail: Value) -> Value {
    let rule = filter_rule(&st.store, &id.user, src);
    if !rule_active(&rule) {
        return detail;
    }
    if let Some(w) = hit_mask(
        &rule,
        &[
            s(detail.get("comic_id").or(detail.get("novel_id"))),
            s(detail.get("title")),
            s(detail.get("author")),
            arr(detail.get("tags"))
                .iter()
                .map(|y| s(Some(y)))
                .collect::<Vec<_>>()
                .join(" "),
            s(detail.get("category")),
        ],
    ) {
        if let Some(m) = detail.as_object_mut() {
            m.insert("masked".into(), json!(true));
            m.insert("masked_reason".into(), json!(w));
        }
        return detail;
    }
    let cid = s(detail.get("comic_id"));
    if cid.is_empty() {
        return detail;
    }
    let texts = comment_texts_for_comic(st, id, src, &cid).await;
    let mut hits = 0usize;
    let mut first = String::new();
    for text in texts {
        if let Some(w) = hit_mask_text(&rule, &text) {
            hits += 1;
            if first.is_empty() {
                first = w;
            }
        }
    }
    if hits > 0 {
        let mut reason = format!("评论命中 {hits} 条：{first}");
        if hits >= 3 {
            reason.push_str("（已加入黑名单）");
            filter_add_auto(&st.store, &id.user, src, &cid);
        }
        if let Some(m) = detail.as_object_mut() {
            m.insert("masked".into(), json!(true));
            m.insert("masked_reason".into(), json!(reason));
        }
    }
    detail
}
pub(super) fn mask_legacy_value(v: Value, rule: &Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(
            a.into_iter()
                .map(|x| mask_legacy_value(x, rule))
                .filter(|x| {
                    if let Some(m) = x.as_object() {
                        let looks = m.contains_key("name")
                            && (m.contains_key("id") || m.contains_key("album_id"));
                        if looks {
                            hit_mask(
                                rule,
                                &[
                                    s(m.get("id").or(m.get("album_id"))),
                                    s(m.get("name").or(m.get("title"))),
                                    author(m.get("author")),
                                    tags(m.get("tags")).join(" "),
                                    cat_title(m.get("category")),
                                ],
                            )
                            .is_none()
                        } else {
                            true
                        }
                    } else {
                        true
                    }
                })
                .collect(),
        ),
        Value::Object(m) => {
            let mut out = serde_json::Map::new();
            for (k, x) in m {
                out.insert(k, mask_legacy_value(x, rule));
            }
            Value::Object(out)
        }
        x => x,
    }
}

