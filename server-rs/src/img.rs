use crate::util::md5hex;
use bytes::Bytes;
use image::codecs::{jpeg::JpegEncoder, png::PngEncoder};
use image::{ExtendedColorType, ImageEncoder, RgbImage, RgbaImage};
use moka::future::Cache;
use reqwest::{header, redirect, Client};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;

static IMG_RAW_HIT: AtomicU64 = AtomicU64::new(0);
static IMG_RAW_MISS: AtomicU64 = AtomicU64::new(0);
static IMG_OUT_HIT: AtomicU64 = AtomicU64::new(0);
static IMG_OUT_MISS: AtomicU64 = AtomicU64::new(0);

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(v4: Ipv4Addr) -> bool {
    if v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_unspecified()
        || v4.is_documentation()
    {
        return false;
    }
    let o = v4.octets();
    // 0.0.0.0/8 (this network), 100.64.0.0/10 (CGNAT), 198.18.0.0/15 (benchmark), 240.0.0.0/4 (reserved)
    if o[0] == 0
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        || o[0] >= 240
    {
        return false;
    }
    true
}

fn is_public_v6(v6: Ipv6Addr) -> bool {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_public_v4(v4);
    }
    if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
        return false;
    }
    let s = v6.segments();
    // fc00::/7 (Unique Local), fe80::/10 (Link-Local), fec0::/10 (Site-Local), 2001:db8::/32 (Documentation)
    if (s[0] & 0xfe00) == 0xfc00
        || (s[0] & 0xffc0) == 0xfe80
        || (s[0] & 0xffc0) == 0xfec0
        || (s[0] == 0x2001 && s[1] == 0x0db8)
    {
        return false;
    }
    true
}

fn is_forbidden_hostname(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    h.is_empty()
        || h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".internal")
        || h == "metadata.google.internal"
}

pub async fn validate_public_url(raw_url: &str) -> Result<url::Url, String> {
    let u = url::Url::parse(raw_url).map_err(|_| "invalid url".to_string())?;
    match u.scheme() {
        "http" | "https" => {}
        _ => return Err("invalid url scheme".into()),
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("credentials in url not allowed".into());
    }
    let host = u.host_str().ok_or_else(|| "missing host".to_string())?;
    if is_forbidden_hostname(host) {
        return Err("forbidden host".into());
    }
    let host_unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host_unbracketed.parse::<IpAddr>() {
        if !is_public_ip(ip) {
            return Err("private ip not allowed".into());
        }
        return Ok(u);
    }
    let port = u.port_or_known_default().unwrap_or(443);
    let addrs = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| "dns lookup failed".to_string())?;
    let mut resolved_any = false;
    for sa in addrs {
        resolved_any = true;
        if !is_public_ip(sa.ip()) {
            return Err("private ip not allowed".into());
        }
    }
    if !resolved_any {
        return Err("dns lookup returned no addresses".into());
    }
    Ok(u)
}

fn safe_redirect_policy() -> redirect::Policy {
    redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("too many redirects");
        }
        let u = attempt.url();
        if u.scheme() != "http" && u.scheme() != "https" {
            return attempt.error("blocked redirect scheme");
        }
        if let Some(host) = u.host_str() {
            if is_forbidden_hostname(host) {
                return attempt.error("blocked redirect host");
            }
            let h = host.trim_start_matches('[').trim_end_matches(']');
            if let Ok(ip) = h.parse::<IpAddr>() {
                if !is_public_ip(ip) {
                    return attempt.error("blocked redirect to private ip");
                }
            }
        } else {
            return attempt.error("blocked redirect without host");
        }
        attempt.follow()
    })
}

#[derive(Clone)]
pub struct Img {
    inner: Arc<Inner>,
}
struct Inner {
    verify: Client,
    noverify: Client,
    raw: Cache<String, Arc<(Bytes, String)>>,
    out: Cache<String, Arc<(Bytes, String)>>,
    fetch_sem: Arc<tokio::sync::Semaphore>,
    transform_sem: Arc<tokio::sync::Semaphore>,
}
impl Img {
    pub fn new() -> Self {
        let cap: u64 = std::env::var("JM_IMAGE_CACHE_MB")
            .ok()
            .and_then(|x| x.parse().ok())
            .unwrap_or(256)
            * 1024
            * 1024;
        let mk = |bad: bool| {
            Client::builder()
                .pool_max_idle_per_host(64)
                .pool_idle_timeout(Duration::from_secs(90))
                .tcp_keepalive(Duration::from_secs(30))
                .timeout(Duration::from_secs(15))
                .redirect(safe_redirect_policy())
                .danger_accept_invalid_certs(bad)
                .build()
                .unwrap()
        };
        let weigh = |_: &String, v: &Arc<(Bytes, String)>| -> u32 {
            (v.0.len() + 64).min(u32::MAX as usize) as u32
        };
        Img {
            inner: Arc::new(Inner {
                verify: mk(false),
                noverify: mk(true),
                raw: Cache::builder().max_capacity(cap).weigher(weigh).build(),
                out: Cache::builder()
                    .max_capacity(cap / 3)
                    .weigher(weigh)
                    .build(),
                fetch_sem: Arc::new(tokio::sync::Semaphore::new(
                    std::env::var("JM_IMAGE_FETCH_CONCURRENCY")
                        .ok()
                        .and_then(|x| x.parse().ok())
                        .unwrap_or(16),
                )),
                transform_sem: Arc::new(tokio::sync::Semaphore::new(
                    std::env::var("JM_IMAGE_TRANSFORM_CONCURRENCY")
                        .ok()
                        .and_then(|x| x.parse().ok())
                        .unwrap_or(2),
                )),
            }),
        }
    }
    pub async fn fetch(&self, url: &str) -> Result<Arc<(Bytes, String)>, String> {
        self.fetch_inner(url, true).await
    }
    #[allow(dead_code)]
    pub async fn fetch_strict_tls(&self, url: &str) -> Result<Arc<(Bytes, String)>, String> {
        self.fetch_inner(url, false).await
    }
    async fn fetch_inner(
        &self,
        url: &str,
        allow_insecure_fallback: bool,
    ) -> Result<Arc<(Bytes, String)>, String> {
        if let Some(v) = self.inner.raw.get(url).await {
            IMG_RAW_HIT.fetch_add(1, Ordering::Relaxed);
            return Ok(v);
        }
        let key = url.to_string();
        let url_owned = url.to_string();
        let inner = self.inner.clone();
        self.inner
            .raw
            .try_get_with(key, async move {
                IMG_RAW_MISS.fetch_add(1, Ordering::Relaxed);
                let host = url::Url::parse(&url_owned)
                    .ok()
                    .and_then(|u| u.host_str().map(|x| x.to_string()))
                    .unwrap_or_default();
                let referer = if host.is_empty() {
                    "https://jmcomic.me/".into()
                } else {
                    format!("https://{host}/")
                };
                let _permit = inner
                    .fetch_sem
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|e| e.to_string())?;
                let send = |c: &Client| {
                    c.get(&url_owned)
                        .header(header::REFERER, &referer)
                        .header(
                            header::USER_AGENT,
                            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/120.0 Safari/537.36",
                        )
                        .send()
                };
                let mut resp = match send(&inner.verify).await {
                    Ok(r) => r,
                    Err(e) if allow_insecure_fallback => {
                        send(&inner.noverify).await.map_err(|_| e.to_string())?
                    }
                    Err(e) => return Err(e.to_string()),
                };
                if !resp.status().is_success() {
                    return Err(format!("HTTP {}", resp.status()));
                }
                if let Some(cl) = resp.content_length() {
                    if cl as usize > MAX_IMAGE_BYTES {
                        return Err("image too large".into());
                    }
                }
                let ct = resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|x| x.to_str().ok())
                    .unwrap_or("image/jpeg")
                    .split(';')
                    .next()
                    .unwrap_or("image/jpeg")
                    .trim()
                    .to_string();
                let hint = resp
                    .content_length()
                    .map(|n| (n as usize).min(2 * 1024 * 1024))
                    .unwrap_or(64 * 1024);
                let mut buf = Vec::with_capacity(hint);
                while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
                    if buf.len().saturating_add(chunk.len()) > MAX_IMAGE_BYTES {
                        return Err("image too large".into());
                    }
                    buf.extend_from_slice(&chunk);
                }
                Ok::<Arc<(Bytes, String)>, String>(Arc::new((Bytes::from(buf), ct)))
            })
            .await
            .map_err(|e| (*e).clone())
    }
    pub async fn fetch_fast(&self, url: &str, secs: u64) -> Result<Arc<(Bytes, String)>, String> {
        match tokio::time::timeout(Duration::from_secs(secs), self.fetch(url)).await {
            Ok(r) => r,
            Err(_) => Err("image fetch timeout".into()),
        }
    }
    pub async fn transform<F>(
        &self,
        key: String,
        src: &Bytes,
        f: F,
    ) -> Result<Arc<(Bytes, String)>, String>
    where
        F: FnOnce(&[u8]) -> Result<(Vec<u8>, String), String> + Send + 'static,
    {
        if let Some(v) = self.inner.out.get(&key).await {
            IMG_OUT_HIT.fetch_add(1, Ordering::Relaxed);
            return Ok(v);
        }
        let input = src.clone();
        let sem = self.inner.transform_sem.clone();
        self.inner
            .out
            .try_get_with(key, async move {
                IMG_OUT_MISS.fetch_add(1, Ordering::Relaxed);
                let permit = sem.acquire_owned().await.map_err(|e| e.to_string())?;
                let r = tokio::task::spawn_blocking(move || {
                    let _p = permit;
                    f(&input)
                })
                .await
                .map_err(|e| e.to_string())??;
                Ok::<Arc<(Bytes, String)>, String>(Arc::new((Bytes::from(r.0), r.1)))
            })
            .await
            .map_err(|e| (*e).clone())
    }
    pub fn stats(&self) -> serde_json::Value {
        serde_json::json!({"raw_entries":self.inner.raw.entry_count(),"raw_bytes":self.inner.raw.weighted_size(),"processed_entries":self.inner.out.entry_count(),"processed_bytes":self.inner.out.weighted_size(),"raw_hits":IMG_RAW_HIT.load(Ordering::Relaxed),"raw_misses":IMG_RAW_MISS.load(Ordering::Relaxed),"processed_hits":IMG_OUT_HIT.load(Ordering::Relaxed),"processed_misses":IMG_OUT_MISS.load(Ordering::Relaxed)})
    }
}
pub fn segnum(eps: i64, sid: i64, name: &str) -> usize {
    if eps < sid {
        return 0;
    };
    if eps < 268850 {
        return 10;
    };
    let h = md5hex(&(eps.to_string() + name));
    let c = h.as_bytes()[31] as usize;
    if eps > 421926 {
        (c % 8) * 2 + 2
    } else {
        (c % 10) * 2 + 2
    }
}
fn encode_jpg_rgb(rgb: &RgbImage, q: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity((rgb.width() as usize * rgb.height() as usize) / 4);
    JpegEncoder::new_with_quality(&mut out, q)
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            ExtendedColorType::Rgb8,
        )
        .map_err(|e| e.to_string())?;
    Ok(out)
}
fn encode_png_rgba(img: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            ExtendedColorType::Rgba8,
        )
        .map_err(|e| e.to_string())?;
    Ok(out)
}
fn descramble_raw(srcb: &[u8], dstb: &mut [u8], w: usize, h: usize, bpp: usize, num: usize) {
    let rem = h % num;
    let ch = h / num;
    let row = w * bpp;
    let mut dy = 0usize;
    for i in (0..num).rev() {
        let start = ch * i;
        let mut end = ch * (i + 1);
        if i == num - 1 {
            end += rem;
        }
        let sh = end - start;
        if sh == 0 {
            continue;
        }
        let s = start * row;
        let d = dy * row;
        let n = sh * row;
        dstb[d..d + n].copy_from_slice(&srcb[s..s + n]);
        dy += sh;
    }
}
pub fn descramble(
    src: &[u8],
    num: usize,
    png: bool,
    quality: u8,
) -> Result<(Vec<u8>, String), String> {
    if num <= 1 {
        return Err("no scramble".into());
    };
    let dyn_im = image::load_from_memory(src).map_err(|e| e.to_string())?;
    let (w, h) = (dyn_im.width() as usize, dyn_im.height() as usize);
    if w == 0 || h == 0 {
        return Err("bad image".into());
    }
    if png {
        let im = dyn_im.into_rgba8();
        let mut out = RgbaImage::new(w as u32, h as u32);
        descramble_raw(im.as_raw(), out.as_mut(), w, h, 4, num);
        Ok((encode_png_rgba(&out)?, "image/png".into()))
    } else {
        let im = dyn_im.into_rgb8();
        let mut out = RgbImage::new(w as u32, h as u32);
        descramble_raw(im.as_raw(), out.as_mut(), w, h, 3, num);
        Ok((encode_jpg_rgb(&out, quality)?, "image/jpeg".into()))
    }
}
pub fn dimensions(src: &[u8]) -> Option<(u32, u32)> {
    let cur = std::io::Cursor::new(src);
    image::ImageReader::new(cur)
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}
pub fn thumb(src: &[u8], width: u32) -> Result<(Vec<u8>, String), String> {
    let im = image::load_from_memory(src).map_err(|e| e.to_string())?;
    let w = im.width();
    if width >= w {
        return Err("no resize".into());
    };
    let rgb = im
        .resize(width, u32::MAX, image::imageops::FilterType::Triangle)
        .into_rgb8();
    Ok((encode_jpg_rgb(&rgb, 82)?, "image/jpeg".into()))
}
