use serde_json::{json, Map, Value};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
pub fn ok(data: Value) -> Value {
    json!({"st":1001,"msg":"ok","data":data})
}
pub fn errst(st: i64, msg: impl Into<String>) -> Value {
    json!({"st":st,"msg":msg.into(),"data":null})
}
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}
pub fn s(v: Option<&Value>) -> String {
    match v {
        None => String::new(),
        Some(Value::String(x)) => x.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(x) => x.to_string(),
    }
}
pub fn i(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Some(Value::String(x)) => x.trim().parse().unwrap_or(0),
        _ => 0,
    }
}
pub fn f(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(x)) => x.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    }
}
pub fn obj(v: &Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}
pub fn arr(v: Option<&Value>) -> Vec<Value> {
    v.and_then(|x| x.as_array()).cloned().unwrap_or_default()
}
pub fn get<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.as_object().and_then(|m| m.get(k))
}
pub fn trimq(v: &str) -> String {
    v.trim().to_string()
}
pub fn author(v: Option<&Value>) -> String {
    match v {
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| s(Some(x)))
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        _ => s(v),
    }
}
pub fn tags(v: Option<&Value>) -> Vec<String> {
    let mut out = Vec::<String>::new();
    let mut add = |x: String| {
        let x = x.trim().to_string();
        if !x.is_empty() && !out.contains(&x) {
            out.push(x)
        }
    };
    match v {
        Some(Value::Array(a)) => {
            for it in a {
                if it.is_string() {
                    add(s(Some(it)))
                } else if let Some(m) = it.as_object() {
                    add(s(m.get("title").or(m.get("name")).or(m.get("tag"))))
                }
            }
        }
        Some(Value::String(x)) => {
            for p in x.replace('，', ",").split(',') {
                add(p.to_string())
            }
        }
        Some(Value::Object(m)) => add(s(m.get("title").or(m.get("name")))),
        _ => {}
    }
    out
}
pub fn cover_url(id: &str) -> String {
    format!("https://cdn-msp.jmapiproxy1.cc/media/albums/{id}.jpg")
}
pub fn novel_cover_url(id: &str) -> String {
    format!("https://cdn-msp.jmapiproxy1.cc/media/novels/{id}.jpg")
}
pub fn cat_title(v: Option<&Value>) -> String {
    match v {
        Some(Value::Object(m)) => s(m.get("title")),
        Some(x) => s(Some(x)),
        None => String::new(),
    }
}
pub fn comic_summary(item: &Value) -> Option<Value> {
    let m = item.as_object()?;
    let id = s(m.get("id").or(m.get("album_id")));
    if id.is_empty() {
        return None;
    }
    let image = s(m.get("image"));
    let image = if image.is_empty() {
        cover_url(&id)
    } else {
        image
    };
    Some(
        json!({"source":"jm","comic_id":id,"title":s(m.get("name").or(m.get("title"))),"author":author(m.get("author")),"cover_url":image,"tags":tags(m.get("tags")),"category":cat_title(m.get("category"))}),
    )
}
pub fn novel_summary(item: &Value) -> Option<Value> {
    let m = item.as_object()?;
    let id = s(m.get("id").or(m.get("novel_id")));
    if id.is_empty() {
        return None;
    }
    let image = s(m.get("image"));
    let image = if image.is_empty() {
        novel_cover_url(&id)
    } else {
        image
    };
    Some(
        json!({"source":"jm","novel_id":id,"title":s(m.get("name").or(m.get("title"))),"author":author(m.get("author")),"cover_url":image,"category":cat_title(m.get("category"))}),
    )
}
pub fn list_content(data: &Value) -> Vec<Value> {
    if let Some(a) = get(data, "content").and_then(|x| x.as_array()) {
        return a.clone();
    }
    if let Some(a) = get(data, "list").and_then(|x| x.as_array()) {
        return a.clone();
    }
    Vec::new()
}
pub fn md5hex(input: &str) -> String {
    format!("{:x}", md5::compute(input.as_bytes()))
}
