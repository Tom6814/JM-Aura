use super::*;

pub(super) fn afdian_credentials() -> (String, String) {
    (
        std::env::var("JM_AURA_AFDIAN_USER_ID")
            .unwrap_or_default()
            .trim()
            .to_string(),
        std::env::var("JM_AURA_AFDIAN_TOKEN")
            .unwrap_or_default()
            .trim()
            .to_string(),
    )
}
pub(super) fn afdian_sign(token: &str, params: &str, ts: i64, user_id: &str) -> String {
    hex::encode(md5::compute(format!("{token}params{params}ts{ts}user_id{user_id}")).0)
}
pub(super) static AFDIAN_HTTP: once_cell::sync::Lazy<reqwest::Client> = once_cell::sync::Lazy::new(|| {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .build()
        .unwrap()
});
pub(super) async fn afdian_query(
    api: &str,
    user_id: &str,
    token: &str,
    params: String,
) -> Result<Value, String> {
    let ts = now();
    let sign = afdian_sign(token, &params, ts, user_id);
    let body = json!({"user_id":user_id,"params":params,"ts":ts,"sign":sign});
    let resp = AFDIAN_HTTP
        .post(api)
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/120 Safari/537.36",
        )
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("afdian HTTP {}", resp.status()));
    }
    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    if i(v.get("ec")) != 200 {
        return Err(format!(
            "afdian ec={} em={}",
            i(v.get("ec")),
            s(v.get("em"))
        ));
    }
    Ok(v.get("data").cloned().unwrap_or(json!({})))
}
pub(super) fn afdian_order_matches(data: &Value, order: &str) -> Option<Value> {
    arr(data.get("list"))
        .into_iter()
        .find(|x| s(x.get("out_trade_no")) == order)
}
pub(super) async fn afdian_fetch_order(
    user_id: &str,
    token: &str,
    order: &str,
) -> Result<Option<Value>, String> {
    let api = "https://afdian.com/api/open/query-order";
    let mut first_page = None;
    if let Ok(page) = afdian_query(
        api,
        user_id,
        token,
        format!(r#"{{"out_trade_no":"{order}"}}"#),
    )
    .await
    {
        if let Some(x) = afdian_order_matches(&page, order) {
            return Ok(Some(x));
        }
        if !arr(page.get("list")).is_empty() {
            first_page = Some(page);
        }
    }
    for page_no in 1..=20 {
        let page = if page_no == 1 && first_page.is_some() {
            first_page.clone().unwrap()
        } else {
            afdian_query(api, user_id, token, format!(r#"{{"page":{page_no}}}"#)).await?
        };
        if let Some(x) = afdian_order_matches(&page, order) {
            return Ok(Some(x));
        }
        let total_page = i(page.get("total_page"));
        if arr(page.get("list")).is_empty() || (total_page > 0 && page_no >= total_page) {
            break;
        }
    }
    Ok(None)
}
pub(crate) fn afdian_migrate_legacy(st: &AppState) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| afdian_migrate_legacy_inner(st));
}
pub(super) fn afdian_migrate_legacy_inner(st: &AppState) {
    let legacy = st.store.doc("afdian.json");
    if !legacy.is_object() {
        return;
    }
    let mut moves = vec![];
    for (user, rec) in obj(&legacy) {
        let order = s(rec.get("order_no"));
        if !user.is_empty() && !order.is_empty() {
            moves.push((user, order, s(rec.get("amount")), i(rec.get("created_at"))));
        }
    }
    if moves.is_empty() {
        return;
    }
    st.store.update(
        "afdian_bindings.json",
        json!({"v":1,"orders":{}}),
        true,
        |d| {
            if !d.is_object() {
                *d = json!({"v":1,"orders":{}});
            }
            let root = d.as_object_mut().unwrap();
            root.insert("v".into(), json!(1));
            if !root.contains_key("orders") {
                root.insert("orders".into(), json!({}));
            }
            let orders = root.get_mut("orders").unwrap().as_object_mut().unwrap();
            for (user, order, amount, at) in moves {
                if orders.contains_key(&order) {
                    continue;
                }
                let mut rec = json!({"u":user,"at":at.max(1)});
                if !amount.is_empty() {
                    rec.as_object_mut()
                        .unwrap()
                        .insert("amt".into(), json!(amount));
                }
                orders.insert(order, rec);
            }
        },
    );
}
pub(super) fn afdian_binding_of(st: &AppState, user: &str) -> Option<(String, i64, String)> {
    afdian_migrate_legacy(st);
    let doc = st.store.doc("afdian_bindings.json");
    let orders_doc = doc.get("orders").cloned().unwrap_or(json!({}));
    for (order, rec) in obj(&orders_doc) {
        if s(rec.get("u")) == user {
            return Some((order, i(rec.get("at")), s(rec.get("amt"))));
        }
    }
    None
}
pub(super) fn afdian_order_owner(st: &AppState, order: &str) -> String {
    afdian_migrate_legacy(st);
    s(st.store
        .doc("afdian_bindings.json")
        .pointer(&format!("/orders/{order}/u")))
}
pub(super) fn afdian_bind(st: &AppState, user: &str, order: &str, amount: &str) {
    st.store.update(
        "afdian_bindings.json",
        json!({"v":1,"orders":{}}),
        true,
        |d| {
            if !d.is_object() {
                *d = json!({"v":1,"orders":{}});
            }
            let root = d.as_object_mut().unwrap();
            root.insert("v".into(), json!(1));
            if !root.contains_key("orders") {
                root.insert("orders".into(), json!({}));
            }
            let orders = root.get_mut("orders").unwrap().as_object_mut().unwrap();
            let old = orders
                .iter()
                .filter_map(|(k, v)| {
                    if s(v.get("u")) == user {
                        Some(k.clone())
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>();
            for k in old {
                orders.remove(&k);
            }
            let mut rec = json!({"u":user,"at":now()});
            if !amount.is_empty() {
                rec.as_object_mut()
                    .unwrap()
                    .insert("amt".into(), json!(amount));
            }
            orders.insert(order.into(), rec);
        },
    );
}
pub(super) fn afdian_bound(st: &AppState, u: &str) -> bool {
    !u.is_empty() && afdian_binding_of(st, u).is_some()
}
pub async fn afdian_binding_get(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let (user_id, token) = afdian_credentials();
    let configured = !user_id.is_empty() && !token.is_empty();
    let mut out = json!({"configured":configured,"donor":false});
    if let Some((order, at, amount)) = afdian_binding_of(&st, &id.site_user) {
        out.as_object_mut()
            .unwrap()
            .insert("donor".into(), json!(true));
        out.as_object_mut()
            .unwrap()
            .insert("order_no".into(), json!(order));
        out.as_object_mut()
            .unwrap()
            .insert("bound_at".into(), json!(at));
        if !amount.is_empty() {
            out.as_object_mut()
                .unwrap()
                .insert("amount".into(), json!(amount));
        }
    }
    env(out)
}
pub(super) static AFDIAN_BIND_ATTEMPTS: once_cell::sync::Lazy<dashmap::DashMap<String, i64>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
pub async fn afdian_binding_post(
    State(st): State<AppState>,
    Extension(id): Extension<Identity>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if id.site_user.is_empty() {
        return fail(1014, "Not authenticated");
    }
    let order = s(body.get("order_no")).trim().to_string();
    if order.len() < 8 || order.len() > 64 || !order.bytes().all(|x| x.is_ascii_digit()) {
        return fail(1002, "订单号格式不正确，请填写纯数字的订单号");
    }
    let owner = afdian_order_owner(&st, &order);
    if !owner.is_empty() && owner != id.site_user {
        return fail(1002, "该订单号已被其他账号绑定");
    }
    let (user_id, token) = afdian_credentials();
    if user_id.is_empty() || token.is_empty() {
        return fail(1002, "本站尚未配置爱发电校验凭证，请联系管理员");
    }
    let t = now();
    if let Some(last) = AFDIAN_BIND_ATTEMPTS.get(&id.site_user).map(|x| *x) {
        let left = last + 20 - t;
        if left > 0 {
            return fail(1002, &format!("操作过于频繁，请 {left} 秒后再试"));
        }
    }
    AFDIAN_BIND_ATTEMPTS.insert(id.site_user.clone(), t);
    let found = match afdian_fetch_order(&user_id, &token, &order).await {
        Ok(x) => x,
        Err(_) => return fail(1002, "爱发电校验失败，请稍后重试"),
    };
    let Some(rec) = found else {
        return fail(
            1002,
            "未查询到该订单，请核对订单号（爱发电「我的」→「订单」）",
        );
    };
    if i(rec.get("status")) != 2 {
        return fail(1002, "该订单尚未支付成功，暂不能用于绑定");
    }
    let amount = s(rec.get("total_amount"));
    afdian_bind(&st, &id.site_user, &order, &amount);
    env(json!({"donor":true,"order_no":order,"bound_at":now(),"amount":amount}))
}
pub(super) static AFDIAN_SPONSOR_CACHE: once_cell::sync::Lazy<dashmap::DashMap<i64, (i64, Value)>> =
    once_cell::sync::Lazy::new(|| dashmap::DashMap::new());
pub async fn afdian_sponsors(
    State(_): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let page = qv(&q, "page", "1").parse::<i64>().unwrap_or(1).max(1);
    let (user_id, token) = afdian_credentials();
    let configured = !user_id.is_empty() && !token.is_empty();
    let mut payload = json!({"configured":configured,"sponsors":[],"total_count":0,"page":page});
    if !configured {
        return env(payload);
    }
    if let Some((exp, cached)) = AFDIAN_SPONSOR_CACHE.get(&page).map(|x| x.clone()) {
        if exp > now() {
            return Json(ok(cached));
        }
    }
    let data = match afdian_query(
        "https://afdian.com/api/open/query-sponsor",
        &user_id,
        &token,
        format!(r#"{{"page":{page}}}"#),
    )
    .await
    {
        Ok(x) => x,
        Err(_) => {
            payload
                .as_object_mut()
                .unwrap()
                .insert("configured".into(), json!(false));
            return env(payload);
        }
    };
    let mut sponsors = arr(data.get("list"))
        .iter()
        .map(|x| {
            let name0 = s(x.pointer("/user/name"));
            json!({"name":if name0.is_empty(){"匿名赞助者".into()}else{name0},"avatar":s(x.pointer("/user/avatar")),"all_sum_amount":s(x.get("all_sum_amount")),"last_pay_time":i(x.get("last_pay_time")),"plan_name":s(x.pointer("/current_plan/name"))})
        })
        .collect::<Vec<_>>();
    sponsors.sort_by_key(|x| -i(x.get("last_pay_time")));
    payload
        .as_object_mut()
        .unwrap()
        .insert("sponsors".into(), json!(sponsors));
    payload
        .as_object_mut()
        .unwrap()
        .insert("total_count".into(), json!(i(data.get("total_count"))));
    AFDIAN_SPONSOR_CACHE.insert(page, (now() + 600, payload.clone()));
    env(payload)
}
