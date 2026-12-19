use crate::util::md5hex;
use bytes::Bytes;
use dashmap::DashMap;
use image::codecs::{jpeg::JpegEncoder, png::PngEncoder};
use image::{ExtendedColorType, ImageEncoder, RgbaImage};
use moka::future::Cache;
use reqwest::{header, Client};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::Mutex;

static IMG_RAW_HIT: AtomicU64 = AtomicU64::new(0);
static IMG_RAW_MISS: AtomicU64 = AtomicU64::new(0);
static IMG_OUT_HIT: AtomicU64 = AtomicU64::new(0);
static IMG_OUT_MISS: AtomicU64 = AtomicU64::new(0);
#[derive(Clone)]
pub struct Img {
    inner: Arc<Inner>,
}
struct Inner {
    verify: Client,
    noverify: Client,
    raw: Cache<String, Arc<(Bytes, String)>>,
    out: Cache<String, Arc<(Bytes, String)>>,
    flights: DashMap<String, Arc<Mutex<()>>>,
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
                flights: DashMap::new(),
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
        if let Some(v) = self.inner.raw.get(url).await {
            IMG_RAW_HIT.fetch_add(1, Ordering::Relaxed);
            return Ok(v);
        }
        let lock = self
            .inner
            .flights
            .entry(format!("raw:{url}"))
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let _g = lock.lock().await;
        if let Some(v) = self.inner.raw.get(url).await {
            IMG_RAW_HIT.fetch_add(1, Ordering::Relaxed);
            return Ok(v);
        }
        IMG_RAW_MISS.fetch_add(1, Ordering::Relaxed);
        let host = url::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(|x| x.to_string()))
            .unwrap_or_default();
        let referer = if host.is_empty() {
            "https://jmcomic.me/".into()
        } else {
            format!("https://{host}/")
        };
        let _permit = self
            .inner
            .fetch_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|e| e.to_string())?;
        let send = |c: &Client| {
            c.get(url).header(header::REFERER,&referer).header(header::USER_AGENT,"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/120.0 Safari/537.36").send()
        };
        let resp = match send(&self.inner.verify).await {
            Ok(r) => r,
            Err(_) => send(&self.inner.noverify)
                .await
                .map_err(|e| e.to_string())?,
        };
        if !resp.status().is_success() {
            self.inner.flights.remove(&format!("raw:{url}"));
            return Err(format!("HTTP {}", resp.status()));
        }
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|x| x.to_str().ok())
            .unwrap_or("image/jpeg")
            .split(';')
            .next()
            .unwrap_or("image/jpeg")
            .to_string();
        let b = resp.bytes().await.map_err(|e| e.to_string())?;
        if b.len() > 32 * 1024 * 1024 {
            return Err("image too large".into());
        }
        let v = Arc::new((b, ct));
        self.inner.raw.insert(url.to_string(), v.clone()).await;
        self.inner.flights.remove(&format!("raw:{url}"));
        Ok(v)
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
        let lock = self
            .inner
            .flights
            .entry(format!("out:{key}"))
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone();
        let _g = lock.lock().await;
        if let Some(v) = self.inner.out.get(&key).await {
            IMG_OUT_HIT.fetch_add(1, Ordering::Relaxed);
            return Ok(v);
        }
        IMG_OUT_MISS.fetch_add(1, Ordering::Relaxed);
        let input = src.clone();
        let permit = self
            .inner
            .transform_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|e| e.to_string())?;
        let r = tokio::task::spawn_blocking(move || {
            let _p = permit;
            f(&input)
        })
        .await
        .map_err(|e| e.to_string())??;
        let v = Arc::new((Bytes::from(r.0), r.1));
        self.inner.out.insert(key.clone(), v.clone()).await;
        self.inner.flights.remove(&format!("out:{key}"));
        Ok(v)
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
fn decode(src: &[u8]) -> Result<RgbaImage, String> {
    Ok(image::load_from_memory(src)
        .map_err(|e| e.to_string())?
        .to_rgba8())
}
fn encode_jpg(img: &RgbaImage, q: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let rgb = image::DynamicImage::ImageRgba8(img.clone()).to_rgb8();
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
fn encode_png(img: &RgbaImage) -> Result<Vec<u8>, String> {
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
pub fn descramble(
    src: &[u8],
    num: usize,
    png: bool,
    quality: u8,
) -> Result<(Vec<u8>, String), String> {
    if num <= 1 {
        return Err("no scramble".into());
    };
    let im = decode(src)?;
    let (w, h) = (im.width() as usize, im.height() as usize);
    if w == 0 || h == 0 {
        return Err("bad image".into());
    }
    let mut out = RgbaImage::new(w as u32, h as u32);
    let rem = h % num;
    let ch = h / num;
    let mut dy = 0usize;
    for i in (0..num).rev() {
        let start = ch * i;
        let mut end = ch * (i + 1);
        if i == num - 1 {
            end += rem
        }
        let sh = end - start;
        if sh == 0 {
            continue;
        }
        let row = w * 4;
        let srcb = im.as_raw();
        let dstb = out.as_mut();
        for y in 0..sh {
            let s = (start + y) * row;
            let d = (dy + y) * row;
            dstb[d..d + row].copy_from_slice(&srcb[s..s + row])
        }
        dy += sh;
    }
    if png {
        Ok((encode_png(&out)?, "image/png".into()))
    } else {
        Ok((encode_jpg(&out, quality)?, "image/jpeg".into()))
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
    let im = im
        .resize(width, u32::MAX, image::imageops::FilterType::Triangle)
        .to_rgba8();
    Ok((encode_jpg(&im, 82)?, "image/jpeg".into()))
}
