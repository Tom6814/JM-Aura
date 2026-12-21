use super::*;

// 图片失败短缓存：上游确实存在一批「404 / 200 但空 body / HTML」的坏图。
// 不缓存失败时，前端重试与爬虫会把同一个坏 URL 反复打穿到上游；这里只缓存
// 很小的错误对象，命中后仍在后端直接返回同样的错误，不把 5xx 交给 CDN 缓存。
static IMAGE_NEGATIVE_CACHE: once_cell::sync::Lazy<
    moka::sync::Cache<String, (i64, i64, StatusCode, String)>,
> = once_cell::sync::Lazy::new(|| {
    moka::sync::Cache::builder()
        .max_capacity(20_000)
        .time_to_live(Duration::from_secs(15 * 60))
        .build()
});

pub async fn fetch_jm_image(st: &AppState, url: &str) -> Result<Arc<(Bytes, String)>, String> {
    let mut urls = vec![url.to_string()];
    if let Ok(u) = url::Url::parse(url) {
        if let Some(host) = u.host_str() {
            if is_allowed_jm_image_domain(host) {
                for d in IMAGE_DOMAINS {
                    if *d != host {
                        let mut x = u.clone();
                        if x.set_host(Some(d)).is_ok() {
                            urls.push(x.to_string())
                        }
                    }
                }
            }
        }
    }
    let mut last = "image fetch failed".to_string();
    for u in urls {
        match st.img.fetch_fast(&u, 3).await {
            Ok(v) => return Ok(v),
            Err(e) => last = e,
        }
    }
    Err(last)
}
fn img_error_resp(status: StatusCode, msg: &str) -> Response {
    let mut r = (status, Json(errst(1002, msg))).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn negative_ttl(err: &str) -> i64 {
    // 404 与「无效图片」在一刻钟内基本不会变好；429/超时/5xx 只短暂吸收重试风暴。
    if err.starts_with("HTTP 404") || err.contains("invalid image") || err.contains("not an image")
    {
        15 * 60
    } else if err.starts_with("HTTP 429") || err.contains("timeout") {
        30
    } else {
        90
    }
}

fn negative_lookup(key: &str) -> Option<Response> {
    let (at, ttl, status, msg) = IMAGE_NEGATIVE_CACHE.get(key)?;
    if now() - at > ttl {
        IMAGE_NEGATIVE_CACHE.invalidate(key);
        return None;
    }
    Some(img_error_resp(status, &msg))
}

fn negative_store(key: String, status: StatusCode, err: &str) {
    let msg: String = err.chars().take(160).collect();
    IMAGE_NEGATIVE_CACHE.insert(key, (now(), negative_ttl(err), status, msg));
}
pub fn is_allowed_jm_image_domain(d: &str) -> bool {
    IMAGE_DOMAINS
        .iter()
        .any(|host| host.eq_ignore_ascii_case(d))
}
fn is_allowed_image_content_type(ct: &str) -> bool {
    let c = ct.trim().to_ascii_lowercase();
    c.starts_with("image/") || c == "application/octet-stream" || c == "binary/octet-stream"
}
pub async fn image_proxy(
    State(st): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let url = qv(&q, "url", "");
    if let Err(e) = crate::img::validate_public_url(&url).await {
        return img_error_resp(StatusCode::BAD_REQUEST, &e);
    }
    let w = qi(&q, "w", 0).clamp(0, 1600) as u32;
    let neg_key = format!("img:{url}");
    if let Some(r) = negative_lookup(&neg_key) {
        return r;
    }
    let raw = match fetch_jm_image(&st, &url).await {
        Ok(x) => x,
        Err(e) => {
            negative_store(neg_key, StatusCode::BAD_GATEWAY, &e);
            return img_error_resp(StatusCode::BAD_GATEWAY, &e);
        }
    };
    if !is_allowed_image_content_type(&raw.1) {
        return img_error_resp(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "upstream response is not an image",
        );
    }
    if w >= 32 {
        let small_enough = crate::img::dimensions(&raw.0)
            .map(|(sw, _)| sw <= w + 16)
            .unwrap_or(false);
        if !small_enough {
            let key = format!("thumb:{w}:{url}");
            let src = raw.0.clone();
            if let Ok(v) = st
                .img
                .transform(key, &src, move |b| crate::img::thumb(b, w))
                .await
            {
                return bytes_resp(
                    v.0.clone(),
                    &v.1,
                    "public, max-age=604800, stale-while-revalidate=86400, stale-if-error=86400",
                );
            }
        }
    }
    bytes_resp(
        raw.0.clone(),
        &raw.1,
        "public, max-age=604800, stale-while-revalidate=86400, stale-if-error=86400",
    )
}
pub async fn chapter_image(
    State(st): State<AppState>,
    Path((photo, name)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let neg_key = format!("chapter:{photo}:{name}");
    if let Some(r) = negative_lookup(&neg_key) {
        return r;
    }
    let mut domains = vec![];
    let d = qv(&q, "domain", "");
    if is_allowed_jm_image_domain(&d) {
        domains.push(d)
    }
    for x in IMAGE_DOMAINS {
        if !domains.iter().any(|y| y == x) {
            domains.push((*x).to_string())
        }
    }
    let mut last = String::new();
    let mut raw = None;
    for d in domains {
        let url = format!("https://{d}/media/photos/{photo}/{name}");
        match st.img.fetch_fast(&url, 3).await {
            Ok(v) => {
                raw = Some(v);
                break;
            }
            Err(e) => last = e,
        }
    }
    let Some(raw) = raw else {
        let err = if last.is_empty() {
            String::from("Image not found")
        } else {
            last
        };
        negative_store(neg_key, StatusCode::BAD_GATEWAY, &err);
        return img_error_resp(StatusCode::BAD_GATEWAY, &err);
    };
    let eps = photo.parse::<i64>().unwrap_or(0);
    let sid = qi(&q, "scramble", 0);
    let lname = name.to_lowercase();
    let pic = name.split('.').next().unwrap_or(&name);
    let num = crate::img::segnum(eps, sid, pic);
    if sid > 0 && !lname.ends_with(".gif") && num > 1 {
        let key = format!("dsc:{sid}:{photo}:{name}");
        let src = raw.0.clone();
        if let Ok(v) = st
            .img
            .transform(key, &src, move |b| {
                crate::img::descramble(b, num, false, 90)
            })
            .await
        {
            return bytes_resp(v.0.clone(), &v.1, "public, max-age=31536000, immutable, stale-while-revalidate=86400, stale-if-error=86400");
        }
    }
    bytes_resp(
        raw.0.clone(),
        &raw.1,
        "public, max-age=31536000, immutable, stale-while-revalidate=86400, stale-if-error=86400",
    )
}
