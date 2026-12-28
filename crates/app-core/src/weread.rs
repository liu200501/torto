//! WeRead (微信读书) web API client and lazy online book source.
//!
//! The request signing, chapter decryption and response validation mirror the
//! reference implementation in MyDouyin's `weread` built-in plugin. Books are
//! read directly through the API: the table of contents, chapter text and
//! decrypted images are fetched on demand by `WereadOnlineSource` without
//! importing anything into the local library or creating an EPUB file.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const WR: &str = "https://weread.qq.com";
pub const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/155.0.0.0 Safari/537.36";
pub const LOGIN_CONFIRM_URL: &str = "https://weread.qq.com/web/confirm?uid=";

#[derive(Debug, Clone)]
pub struct WereadError {
    pub code: i64,
    pub message: String,
}

impl WereadError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for WereadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for WereadError {}

impl From<reqwest::Error> for WereadError {
    fn from(value: reqwest::Error) -> Self {
        Self::new(-1, format!("微信读书网络请求失败：{value}"))
    }
}
impl From<std::io::Error> for WereadError {
    fn from(value: std::io::Error) -> Self {
        Self::new(-1, value.to_string())
    }
}

pub type WereadResult<T> = Result<T, WereadError>;

// ---------- MD5 (self-contained so importing works without extra crates) ----------

fn md5_bytes(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    let mut data = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_le_bytes());
    let mut a0 = 0x67452301u32;
    let mut b0 = 0xefcdab89u32;
    let mut c0 = 0x98badcfeu32;
    let mut d0 = 0x10325476u32;
    for chunk in data.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, word) in m.iter_mut().enumerate() {
            *word = u32::from_le_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub fn md5_hex(text: &str) -> String {
    hex_lower(&md5_bytes(text.as_bytes()))
}

pub fn sha256_bytes_hex(data: &[u8]) -> String {
    hex_lower(&Sha256::digest(data))
}

pub fn sha256_hex(text: &str) -> String {
    hex_lower(&Sha256::digest(text.as_bytes()))
}

// ---------- crypto primitives ----------

pub fn encode_uri_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')');
        if keep {
            out.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

pub fn encode_e(input: &str) -> String {
    let sum = md5_hex(input);
    let mut out = sum[..3].to_string();
    let mut parts = Vec::new();
    let mut kind = "4";
    if !input.is_empty() && input.chars().all(|c| c.is_ascii_digit()) {
        kind = "3";
        let chars = input.chars().collect::<Vec<_>>();
        let mut i = 0;
        while i < chars.len() {
            let end = (i + 9).min(chars.len());
            let chunk = chars[i..end].iter().collect::<String>();
            let n = chunk.parse::<u64>().unwrap_or(0);
            parts.push(format!("{n:x}"));
            i = end;
        }
    } else {
        let mut hex = String::new();
        for ch in input.encode_utf16() {
            use std::fmt::Write as _;
            let _ = write!(hex, "{:x}", ch as u32);
        }
        parts.push(hex);
    }
    out.push_str(kind);
    out.push('2');
    out.push_str(&sum[sum.len() - 2..]);
    for (i, part) in parts.iter().enumerate() {
        out.push_str(&format!("{:02x}", part.len()));
        out.push_str(part);
        if i + 1 < parts.len() {
            out.push('g');
        }
    }
    if out.len() < 0x14 {
        let need = 0x14 - out.len();
        out.push_str(&sum[..need.min(sum.len())]);
    }
    let tail = md5_hex(&out);
    out.push_str(&tail[..3]);
    out
}

pub fn sorted_qs(params: &BTreeMap<String, String>) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{k}={}", encode_uri_component(v)))
        .collect::<Vec<_>>()
        .join("&")
}

pub fn chapter_sign(qs: &str) -> String {
    let codes = qs.chars().map(|c| c as i32).collect::<Vec<_>>();
    let n = codes.len() as i32;
    let mut h1: i32 = 0x1505_1505;
    let mut h2: i32 = 0x1505_1505;
    let mut i = n - 1;
    while i > 0 {
        h1 = 0x7fff_ffff & (h1 ^ codes[i as usize].wrapping_shl(((n - i) % 30) as u32));
        h2 = 0x7fff_ffff & (h2 ^ codes[(i - 1) as usize].wrapping_shl((i % 30) as u32));
        i -= 2;
    }
    format!("{:x}", (h1.wrapping_add(h2)) as u32)
}

pub fn chk_strip(data: &str) -> String {
    let chars = data.chars().collect::<Vec<_>>();
    if chars.len() <= 32 {
        return data.to_string();
    }
    let head = chars[..32].iter().collect::<String>();
    let rest = chars[32..].iter().collect::<String>();
    if md5_hex(&rest).eq_ignore_ascii_case(&head) {
        rest
    } else {
        String::new()
    }
}

pub fn dt_positions(s: &str) -> Vec<usize> {
    let chars = s.chars().collect::<Vec<_>>();
    let n = chars.len();
    if n < 4 {
        return Vec::new();
    }
    if n < 11 {
        return vec![0, 2];
    }
    let cnt = 4usize.min(n.div_ceil(10));
    let mut digits = String::new();
    for i in (n - cnt..n).rev() {
        let code = chars[i] as u32;
        let bin = format!("{code:b}");
        let mut v: u64 = 0;
        for b in bin.chars() {
            v = v * 4 + if b == '1' { 1 } else { 0 };
        }
        digits.push_str(&v.to_string());
    }
    let limit = n.saturating_sub(cnt + 2);
    if limit == 0 {
        return Vec::new();
    }
    let w = limit.to_string().len();
    let mut out = Vec::new();
    let dbytes = digits.chars().collect::<Vec<_>>();
    let mut off = 0usize;
    while out.len() < 10 && off + w < dbytes.len() {
        let slice = dbytes[off..(off + w).min(dbytes.len())].iter().collect::<String>();
        let v = slice.parse::<usize>().unwrap_or(0);
        out.push(v % limit);
        if off + 1 < dbytes.len() {
            let slice2 = dbytes[off + 1..(off + 1 + w).min(dbytes.len())]
                .iter()
                .collect::<String>();
            let v2 = slice2.parse::<usize>().unwrap_or(0);
            out.push(v2 % limit);
        }
        off += w;
    }
    out
}

fn b64_std_decode(s: &str) -> Vec<u8> {
    let filtered = s
        .chars()
        .take_while(|c| *c != '=')
        .filter(|c| c.is_ascii_alphanumeric() || *c == '+' || *c == '/')
        .collect::<String>();
    let mut padded = filtered;
    while padded.len() % 4 != 0 {
        padded.push('=');
    }
    base64::engine::general_purpose::STANDARD
        .decode(padded)
        .unwrap_or_default()
}

pub fn decrypt_dt(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut arr = input.chars().skip(1).collect::<Vec<_>>();
    let pos = dt_positions(&arr.iter().collect::<String>());
    let mut i = pos.len().saturating_sub(1);
    while i >= 1 {
        for j in (0..=1).rev() {
            let a = pos[i] + j;
            let b = pos[i - 1] + j;
            if a < arr.len() && b < arr.len() {
                arr.swap(a, b);
            }
        }
        i = i.saturating_sub(2);
    }
    let decoded = b64_std_decode(&arr.into_iter().collect::<String>());
    String::from_utf8_lossy(&decoded).into_owned()
}

pub fn chapter_content_params(
    book_id: &str,
    chapter_uid: i64,
    st: i64,
    ct: i64,
    r: i64,
) -> BTreeMap<String, String> {
    let mut p = BTreeMap::new();
    p.insert("b".into(), encode_e(book_id));
    p.insert("c".into(), encode_e(&chapter_uid.to_string()));
    p.insert("r".into(), r.to_string());
    p.insert("st".into(), st.to_string());
    p.insert("ct".into(), ct.to_string());
    p.insert("ps".into(), encode_e(&ct.to_string()));
    p.insert("pc".into(), encode_e(&ct.to_string()));
    p.insert("sc".into(), "0".into());
    let qs = sorted_qs(&p);
    p.insert("s".into(), chapter_sign(&qs));
    p
}

#[derive(Debug, Clone, Default)]
pub struct DecryptedChapter {
    pub html: String,
    pub css: String,
    pub text: String,
    pub empty: bool,
    pub err_code: i64,
}

fn strip_frag(raw: &str) -> WereadResult<(String, i64)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return Ok((String::new(), 0));
    }
    if trimmed.starts_with('{') {
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            if let Some(code) = value.get("errCode").and_then(Value::as_i64)
                && code != 0
            {
                return Ok((String::new(), code));
            }
        }
        return Err(WereadError::new(
            -1,
            format!("微信读书返回了无法识别的章节片段：{}", &trimmed[..trimmed.len().min(80)]),
        ));
    }
    Ok((chk_strip(trimmed), 0))
}

pub fn decrypt_fragments(
    bodies: &BTreeMap<String, String>,
    format: &str,
) -> WereadResult<DecryptedChapter> {
    let mut out = DecryptedChapter::default();
    let mut frags = BTreeMap::new();
    let mut first_err = 0;
    for key in ["e0", "e1", "e2", "e3", "t0", "t1"] {
        if let Some(raw) = bodies.get(key) {
            let (body, code) = strip_frag(raw)?;
            frags.insert(key.to_string(), body);
            if first_err == 0 && code != 0 {
                first_err = code;
            }
        }
    }
    out.err_code = first_err;
    if first_err != 0 {
        return Ok(out);
    }
    if format == "txt" {
        let t0 = frags.get("t0").cloned().unwrap_or_default();
        let t1 = frags.get("t1").cloned().unwrap_or_default();
        if t0.is_empty() && t1.is_empty() {
            out.empty = true;
            return Ok(out);
        }
        out.text = decrypt_dt(&format!("{t0}{t1}"));
        return Ok(out);
    }
    let e0 = frags.get("e0").cloned().unwrap_or_default();
    let e1 = frags.get("e1").cloned().unwrap_or_default();
    let e2 = frags.get("e2").cloned().unwrap_or_default();
    let e3 = frags.get("e3").cloned().unwrap_or_default();
    if e0.is_empty() && e1.is_empty() && e3.is_empty() {
        out.empty = true;
        return Ok(out);
    }
    out.css = decrypt_dt(&e2);
    out.html = decrypt_dt(&format!("{e0}{e1}{e3}"));
    Ok(out)
}

// ---------- models ----------

#[derive(Debug, Clone)]
pub struct AuthStatus {
    pub signed_in: bool,
    pub account: String,
    pub vid: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShelfBook {
    pub book_id: String,
    pub title: String,
    pub author: String,
    pub cover: String,
    pub format: String,
    pub finished: i32,
    pub read_progress: i32,
    pub read_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchBook {
    pub book_id: String,
    pub title: String,
    pub author: String,
    pub cover: String,
    pub intro: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookInfo {
    pub book_id: String,
    pub title: String,
    pub author: String,
    pub cover: String,
    pub intro: String,
    pub format: String,
    pub sold_out: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChapterMeta {
    pub chapter_uid: i64,
    pub chapter_idx: i64,
    pub title: String,
    pub level: i64,
    pub word_count: i64,
}

#[derive(Debug, Clone)]
pub struct QrLogin {
    pub uid: String,
    pub url: String,
    pub expires_in_sec: u64,
}

#[derive(Debug, Clone)]
pub struct LoginPoll {
    /// waiting / confirmed / expired / failed
    pub status: &'static str,
    pub message: String,
    pub account: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadPosition {
    pub chapter_uid: i64,
    pub chapter_idx: i64,
    pub offset: i64,
    pub summary: String,
    pub progress: f64,
}

/// 在线微信读书书籍（合成出版物 id）与微信读书接口书籍、章节之间的映射，用于阅读进度回传。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WereadBookMapping {
    pub book_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub chapter_uids: Vec<i64>,
}

// ---------- client ----------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredState {
    #[serde(default)]
    cookies: BTreeMap<String, String>,
    #[serde(default)]
    clock_offset: i64,
    #[serde(default)]
    reader_token: String,
    #[serde(default)]
    promo_guest_id: String,
    #[serde(default)]
    qr_started: BTreeMap<String, i64>,
}

pub struct WereadClient {
    root: PathBuf,
    http: reqwest::Client,
    state: StoredState,
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl WereadClient {
    pub fn new(root: impl Into<PathBuf>) -> WereadResult<Self> {
        let root = root.into();
        let state = std::fs::read(root.join("state.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<StoredState>(&bytes).ok())
            .unwrap_or_default();
        let http = crate::http::builder()
            .user_agent(UA)
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self { root, http, state })
    }

    fn save_state(&self) -> WereadResult<()> {
        std::fs::create_dir_all(&self.root)?;
        let bytes = serde_json::to_vec_pretty(&self.state)
            .map_err(|e| WereadError::new(-1, e.to_string()))?;
        let tmp = self.root.join("state.json.tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(tmp, self.root.join("state.json"))?;
        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn cookie_header(&self) -> String {
        self.state
            .cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub fn signed_in(&self) -> bool {
        self.state.cookies.contains_key("wr_skey") && self.state.cookies.contains_key("wr_vid")
    }

    pub fn user_vid(&self) -> String {
        self.state.cookies.get("wr_vid").cloned().unwrap_or_default()
    }

    pub fn import_cookie(&mut self, raw: &str) -> WereadResult<()> {
        for part in raw.split(';') {
            if let Some((key, value)) = part.trim().split_once('=') {
                let key = key.trim();
                if !key.is_empty() {
                    self.state
                        .cookies
                        .insert(key.to_string(), value.trim().to_string());
                }
            }
        }
        if !self.signed_in() {
            return Err(WereadError::new(
                -2012,
                "Cookie 中缺少 wr_vid 或 wr_skey，无法登录微信读书",
            ));
        }
        self.state.reader_token.clear();
        self.save_state()
    }

    pub fn logout(&mut self) -> WereadResult<()> {
        self.state.cookies.clear();
        self.state.reader_token.clear();
        self.save_state()
    }

    pub fn server_now(&self) -> i64 {
        now_millis() + self.state.clock_offset
    }

    fn note_response(&mut self, headers: &reqwest::header::HeaderMap) {
        if let Some(date) = headers
            .get(reqwest::header::DATE)
            .and_then(|value| value.to_str().ok())
            && let Ok(at) = chrono::DateTime::parse_from_rfc2822(date)
        {
            let offset = at.timestamp_millis() - now_millis();
            if (offset - self.state.clock_offset).abs() > 2000 {
                self.state.clock_offset = offset;
                let _ = self.save_state();
            }
        }
        for value in headers.get_all(reqwest::header::SET_COOKIE) {
            if let Ok(raw) = value.to_str() {
                if let Some((pair, _)) = raw.split_once(';')
                    && let Some((key, val)) = pair.split_once('=')
                {
                    let key = key.trim();
                    if matches!(key, "wr_vid" | "wr_skey" | "wr_rt" | "wr_ql") {
                        self.state
                            .cookies
                            .insert(key.to_string(), val.trim().to_string());
                    }
                }
            }
        }
    }

    async fn raw_request(
        &mut self,
        method: reqwest::Method,
        url: &str,
        body: Option<&Value>,
        extra: &[(&str, &str)],
        timeout: Option<Duration>,
    ) -> WereadResult<(u16, String)> {
        let mut req = self
            .http
            .request(method, url)
            .header("Cookie", self.cookie_header())
            .header("Accept", "application/json, text/plain, */*")
            .header("Accept-Language", "zh-CN,zh;q=0.9")
            .header("Origin", WR);
        for (k, v) in extra {
            req = req.header(*k, *v);
        }
        if let Some(body) = body {
            req = req
                .header("Content-Type", "application/json;charset=UTF-8")
                .json(body);
        }
        if let Some(timeout) = timeout {
            req = req.timeout(timeout);
        }
        let response = req.send().await?;
        let status = response.status().as_u16();
        self.note_response(response.headers());
        let text = response.text().await?;
        Ok((status, text))
    }

    fn err_for(value: &Value) -> WereadError {
        let code = value.get("errCode").and_then(Value::as_i64).unwrap_or(0);
        if matches!(code, -2010 | -2012) {
            return WereadError::new(code, "请先登录微信读书（扫码或导入 Cookie）后再试；未登录只能搜索");
        }
        let message = value
            .get("errMsg")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("errCode {code}"));
        WereadError::new(code, message)
    }

    fn parse_json(text: &str) -> WereadResult<Value> {
        serde_json::from_str(text).map_err(|_| {
            WereadError::new(
                -1,
                format!("微信读书响应不是 JSON：{}", &text[..text.len().min(80)]),
            )
        })
    }

    async fn renew_session(&mut self, path: &str) -> bool {
        if !self.signed_in() {
            return false;
        }
        let ql = self.state.cookies.get("wr_ql").is_some_and(|v| v == "1");
        let body = json!({ "rq": encode_uri_component(path), "ql": ql });
        let Ok((_, text)) = self
            .raw_request(
                reqwest::Method::POST,
                &format!("{WR}/web/login/renewal"),
                Some(&body),
                &[],
                None,
            )
            .await
        else {
            return false;
        };
        let Ok(value) = Self::parse_json(&text) else {
            return false;
        };
        let succ = value.get("succ").and_then(Value::as_i64) == Some(1);
        let code = value.get("errCode").and_then(Value::as_i64).unwrap_or(0);
        let ok = succ || code == -12013 || code == 0;
        let _ = self.save_state();
        ok
    }

    async fn web_call(
        &mut self,
        method: reqwest::Method,
        path: &str,
        query: Option<&[(&str, String)]>,
        body: Option<&Value>,
    ) -> WereadResult<Value> {
        let url = match query {
            Some(params) if !params.is_empty() => format!(
                "{WR}{path}?{}",
                params
                    .iter()
                    .map(|(k, v)| format!("{}={}", encode_uri_component(k), encode_uri_component(v)))
                    .collect::<Vec<_>>()
                    .join("&")
            ),
            _ => format!("{WR}{path}"),
        };
        for attempt in 0..2 {
            let (_, text) = self
                .raw_request(method.clone(), &url, body, &[], None)
                .await?;
            let value = Self::parse_json(&text)?;
            let code = value.get("errCode").and_then(Value::as_i64).unwrap_or(0);
            if code == 0 {
                return Ok(value);
            }
            if matches!(code, -2012 | -2010) && attempt == 0 && self.renew_session(path).await {
                continue;
            }
            return Err(Self::err_for(&value));
        }
        Err(WereadError::new(-2012, "微信读书登录已过期，请重新登录"))
    }

    async fn web_get(&mut self, path: &str, params: &[(&str, String)]) -> WereadResult<Value> {
        self.web_call(reqwest::Method::GET, path, Some(params), None)
            .await
    }

    async fn web_post(&mut self, path: &str, body: &Value) -> WereadResult<Value> {
        self.web_call(reqwest::Method::POST, path, None, Some(body))
            .await
    }

    fn cover_url(raw: &str) -> String {
        let trimmed = raw.trim();
        let mut url = if trimmed.starts_with("//") {
            format!("https:{trimmed}")
        } else {
            trimmed.to_string()
        };
        if let Some(index) = url.rfind("/s_") {
            url = format!("{}/t6_{}", &url[..index], &url[index + 3..]);
        }
        url
    }

    pub async fn fetch_user(&mut self) -> WereadResult<Value> {
        let vid = self.user_vid();
        if vid.is_empty() {
            return Err(WereadError::new(-2012, "缺少 wr_vid，未登录"));
        }
        self.web_get("/web/user", &[("userVid", vid)]).await
    }

    pub async fn auth_status(&mut self) -> AuthStatus {
        if !self.signed_in() {
            return AuthStatus {
                signed_in: false,
                account: String::new(),
                vid: String::new(),
            };
        }
        match self.fetch_user().await {
            Ok(user) => AuthStatus {
                signed_in: true,
                account: user
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                vid: self.user_vid(),
            },
            Err(_) => AuthStatus {
                signed_in: false,
                account: String::new(),
                vid: String::new(),
            },
        }
    }

    pub async fn login_start(&mut self) -> WereadResult<QrLogin> {
        let out = self
            .web_get("/api/auth/getLoginUid", &[])
            .await?;
        let uid = out
            .get("uid")
            .and_then(Value::as_str)
            .ok_or_else(|| WereadError::new(-1, "获取登录二维码失败，请刷新重试"))?
            .to_string();
        let started = now_millis();
        self.state.qr_started.insert(uid.clone(), started);
        let _ = self.save_state();
        Ok(QrLogin {
            url: format!("{LOGIN_CONFIRM_URL}{uid}"),
            uid,
            expires_in_sec: 55,
        })
    }

    pub async fn login_poll(&mut self, uid: &str) -> WereadResult<LoginPoll> {
        let started = self
            .state
            .qr_started
            .get(uid)
            .copied()
            .unwrap_or(0);
        let left = started + 55_000 - now_millis();
        if started == 0 || left <= 0 {
            return Ok(LoginPoll {
                status: "expired",
                message: "二维码已失效，请刷新".into(),
                account: String::new(),
            });
        }
        let timeout = Duration::from_millis((left as u64).min(20_000));
        let url = format!(
            "{WR}/api/auth/getLoginInfo?uid={}&otp=",
            encode_uri_component(uid)
        );
        let text = match self
            .raw_request(reqwest::Method::GET, &url, None, &[], Some(timeout))
            .await
        {
            Ok((_, text)) => text,
            Err(_) => {
                return Ok(LoginPoll {
                    status: "waiting",
                    message: "等待微信扫码确认…".into(),
                    account: String::new(),
                });
            }
        };
        let out = Self::parse_json(&text)?;
        if out.get("errCode").and_then(Value::as_i64).unwrap_or(0) != 0 {
            return Err(Self::err_for(&out));
        }
        let succeed = out.get("succeed").and_then(Value::as_bool).unwrap_or(false)
            || out.get("succeed").and_then(Value::as_i64) == Some(1);
        let vid = out
            .get("webLoginVid")
            .map(|v| v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()))
            .unwrap_or_default();
        let token = out
            .get("accessToken")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if succeed && !vid.is_empty() && !token.is_empty() {
            self.state.qr_started.remove(uid);
            self.state.cookies.insert("wr_vid".into(), vid);
            self.state.cookies.insert("wr_skey".into(), token);
            self.state.reader_token.clear();
            let _ = self.save_state();
            let auth = self.auth_status().await;
            return Ok(LoginPoll {
                status: "confirmed",
                message: "已登录".into(),
                account: if auth.account.is_empty() {
                    "已登录".into()
                } else {
                    auth.account
                },
            });
        }
        let logic = out.get("logicCode").and_then(Value::as_str).unwrap_or("");
        Ok(match logic {
            "LOGIN_TIMEOUT" => LoginPoll {
                status: "expired",
                message: "二维码已失效，请刷新".into(),
                account: String::new(),
            },
            "NEED_OTP" => LoginPoll {
                status: "failed",
                message: "微信要求输入手机上显示的验证码，请刷新二维码后重试".into(),
                account: String::new(),
            },
            _ => LoginPoll {
                status: "waiting",
                message: "等待微信扫码确认…".into(),
                account: String::new(),
            },
        })
    }

    pub async fn fetch_shelf(&mut self) -> WereadResult<Vec<ShelfBook>> {
        let out = self
            .web_get(
                "/web/shelf/sync",
                &[
                    ("synckey", "0".into()),
                    ("teenmode", "0".into()),
                    ("lm", "0".into()),
                    ("lecture", "0".into()),
                ],
            )
            .await?;
        let mut progress = std::collections::HashMap::new();
        let mut read_at = std::collections::HashMap::new();
        if let Some(items) = out.get("bookProgress").and_then(Value::as_array) {
            for item in items {
                let Some(id) = item.get("bookId").and_then(Value::as_str) else {
                    continue;
                };
                progress.insert(id.to_string(), item.get("progress").and_then(Value::as_i64).unwrap_or(0) as i32);
                read_at.insert(id.to_string(), item.get("updateTime").and_then(Value::as_i64).unwrap_or(0) * 1000);
            }
        }
        let mut books = Vec::new();
        if let Some(items) = out.get("books").and_then(Value::as_array) {
            for item in items {
                let Some(id) = item.get("bookId").and_then(Value::as_str) else {
                    continue;
                };
                books.push(ShelfBook {
                    book_id: id.to_string(),
                    title: item.get("title").and_then(Value::as_str).unwrap_or_default().to_string(),
                    author: item.get("author").and_then(Value::as_str).unwrap_or_default().to_string(),
                    cover: Self::cover_url(item.get("cover").and_then(Value::as_str).unwrap_or_default()),
                    format: item.get("format").and_then(Value::as_str).unwrap_or("epub").to_string(),
                    finished: item.get("finished").and_then(Value::as_i64).unwrap_or(0) as i32,
                    read_progress: progress.get(id).copied().unwrap_or(0),
                    read_at: read_at.get(id).copied().unwrap_or(0),
                });
            }
        }
        Ok(books)
    }

    pub async fn search_books(
        &mut self,
        keyword: &str,
        count: i64,
        offset: i64,
    ) -> WereadResult<Vec<SearchBook>> {
        let out = self
            .web_get(
                "/web/search/global",
                &[
                    ("keyword", keyword.to_string()),
                    ("maxIdx", offset.to_string()),
                    ("fragmentSize", "120".into()),
                    ("count", count.to_string()),
                ],
            )
            .await?;
        let mut books = Vec::new();
        if let Some(items) = out.get("books").and_then(Value::as_array) {
            for item in items {
                let book = item.get("bookInfo").unwrap_or(item);
                let id = book.get("bookId").and_then(Value::as_str).unwrap_or_default();
                if id.is_empty() {
                    continue;
                }
                books.push(SearchBook {
                    book_id: id.to_string(),
                    title: book.get("title").and_then(Value::as_str).unwrap_or_default().to_string(),
                    author: book.get("author").and_then(Value::as_str).unwrap_or_default().to_string(),
                    cover: Self::cover_url(book.get("cover").and_then(Value::as_str).unwrap_or_default()),
                    intro: book.get("intro").and_then(Value::as_str).unwrap_or_default().to_string(),
                });
            }
        }
        Ok(books)
    }

    pub async fn fetch_book_info(&mut self, book_id: &str) -> WereadResult<BookInfo> {
        let out = self
            .web_get("/web/book/info", &[("bookId", book_id.to_string())])
            .await?;
        let book = if out.get("bookId").is_some() {
            &out
        } else {
            out.get("bookInfo").unwrap_or(&out)
        };
        let soldout = book.get("soldout").and_then(Value::as_i64).unwrap_or(0);
        Ok(BookInfo {
            book_id: book
                .get("bookId")
                .and_then(Value::as_str)
                .unwrap_or(book_id)
                .to_string(),
            title: book.get("title").and_then(Value::as_str).unwrap_or_default().to_string(),
            author: book.get("author").and_then(Value::as_str).unwrap_or_default().to_string(),
            cover: Self::cover_url(book.get("cover").and_then(Value::as_str).unwrap_or_default()),
            intro: book.get("intro").and_then(Value::as_str).unwrap_or_default().to_string(),
            format: book.get("format").and_then(Value::as_str).unwrap_or("epub").to_string(),
            sold_out: matches!(soldout, 1 | 2),
        })
    }

    pub async fn fetch_chapter_infos(&mut self, book_id: &str) -> WereadResult<Vec<ChapterMeta>> {
        let body = json!({ "bookIds": [book_id], "synckeys": [0], "teenmode": 0 });
        let out = self.web_post("/web/book/chapterInfos", &body).await?;
        let mut updated = Vec::new();
        if let Some(data) = out.get("data").and_then(Value::as_array) {
            for entry in data {
                if entry.get("bookId").and_then(Value::as_str) == Some(book_id)
                    && let Some(items) = entry.get("updated").and_then(Value::as_array)
                {
                    updated = items.clone();
                    break;
                }
            }
            if updated.is_empty()
                && let Some(first) = data.first()
                && let Some(items) = first.get("updated").and_then(Value::as_array)
            {
                updated = items.clone();
            }
        }
        Ok(updated
            .into_iter()
            .map(|item| ChapterMeta {
                chapter_uid: item.get("chapterUid").and_then(Value::as_i64).unwrap_or(0),
                chapter_idx: item.get("chapterIdx").and_then(Value::as_i64).unwrap_or(0),
                title: item.get("title").and_then(Value::as_str).unwrap_or_default().to_string(),
                level: item.get("level").and_then(Value::as_i64).unwrap_or(0),
                word_count: item.get("wordCount").and_then(Value::as_i64).unwrap_or(0),
            })
            .collect())
    }

    async fn fetch_fragment(
        &mut self,
        endpoint: &str,
        book_id: &str,
        chapter_uid: i64,
        st: i64,
    ) -> WereadResult<String> {
        let ct = self.server_now() / 1000;
        let rnd = (now_millis().unsigned_abs() % 10_000) as i64;
        let params = chapter_content_params(book_id, chapter_uid, st, ct, rnd * rnd);
        let body = json!(params);
        let referer = format!("{WR}/web/reader/{}", encode_e(book_id));
        let (_, text) = self
            .raw_request(
                reqwest::Method::POST,
                &format!("{WR}/web/book/chapter/{endpoint}"),
                Some(&body),
                &[("Referer", &referer)],
                None,
            )
            .await?;
        Ok(text.trim().to_string())
    }

    async fn fetch_all_fragments(
        &mut self,
        endpoints: &[(&str, i64)],
        book_id: &str,
        chapter_uid: i64,
    ) -> WereadResult<Vec<String>> {
        let mut bodies = Vec::new();
        for (ep, st) in endpoints {
            bodies.push(self.fetch_fragment(ep, book_id, chapter_uid, *st).await?);
        }
        Ok(bodies)
    }

    async fn read_chapter(
        &mut self,
        book_id: &str,
        chapter_uid: i64,
        format: &str,
        word_count: i64,
    ) -> WereadResult<(DecryptedChapter, bool)> {
        let is_txt = format == "txt";
        let endpoints: &[(&str, i64)] = if is_txt {
            &[("t_0", 0), ("t_1", 0)]
        } else {
            &[("e_0", 0), ("e_1", 0), ("e_2", 1), ("e_3", 0)]
        };
        let mut bodies = self.fetch_all_fragments(endpoints, book_id, chapter_uid).await?;
        if bodies.iter().any(|body| body.contains("\"errCode\":-2012") || body.contains("\"errCode\":-2010"))
            && self.renew_session(&format!("/web/reader/{}", encode_e(book_id))).await
        {
            bodies = self.fetch_all_fragments(endpoints, book_id, chapter_uid).await?;
        }
        let text_at: &[usize] = if is_txt { &[0, 1] } else { &[0, 1, 3] };
        let missing = |bodies: &[String]| {
            text_at
                .iter()
                .any(|i| bodies.get(*i).is_none_or(|b| b.is_empty() || b.starts_with('{')))
        };
        for delay in [300u64, 700, 1500] {
            if !missing(&bodies) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(delay)).await;
            bodies = self.fetch_all_fragments(endpoints, book_id, chapter_uid).await?;
        }
        let keys: &[&str] = if is_txt { &["t0", "t1"] } else { &["e0", "e1", "e2", "e3"] };
        let mut frags = BTreeMap::new();
        for (i, key) in keys.iter().enumerate() {
            frags.insert((*key).to_string(), bodies.get(i).cloned().unwrap_or_default());
        }
        let plain = decrypt_fragments(&frags, if is_txt { "txt" } else { "epub" })?;
        let source = if is_txt { &plain.text } else { &plain.html };
        let preview = if is_txt {
            !source.is_empty()
                && source.trim_end().ends_with("...")
                && word_count > 0
                && (source.chars().count() as i64) < word_count / 2
        } else {
            !plain.html.is_empty() && !plain.html.contains('<')
        };
        Ok((plain, preview))
    }

    async fn fetch_bytes(&self, url: &str) -> Option<Vec<u8>> {
        if url.is_empty() {
            return None;
        }
        let response = crate::http::builder()
            .user_agent(UA)
            .timeout(Duration::from_secs(20))
            .build()
            .ok()?
            .get(url)
            .header("Referer", WR)
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        response.bytes().await.ok().map(|b| b.to_vec())
    }

    async fn rewrite_images(&self, html: &str, images: &mut BTreeMap<String, Vec<u8>>) -> String {
        let mut out = String::with_capacity(html.len());
        let bytes = html.as_bytes();
        let mut cursor = 0usize;
        while let Some(rel) = html[cursor..].find("<img") {
            let start = cursor + rel;
            let Some(end_rel) = find_tag_end(&html[start..]) else {
                out.push_str(&html[cursor..]);
                return out;
            };
            let end = start + end_rel;
            out.push_str(&html[cursor..start]);
            let tag = &html[start..=end];
            let mut rewritten = tag.to_string();
            if let Some((attr_start, attr_end, url)) = find_src_attr(tag) {
                if url.starts_with("http://") || url.starts_with("https://") {
                    if let Some(data) = self.fetch_bytes(&url).await {
                        let digest = hex_lower(&Sha256::digest(&data));
                        let ext = guess_image_ext(&url, &data);
                        let name = format!("img_{}.{}", &digest[..16], ext);
                        images.insert(name.clone(), data);
                        let replacement = format!("src=\"images/{name}\"");
                        rewritten = format!(
                            "{}{}{}",
                            &tag[..attr_start],
                            replacement,
                            &tag[attr_end..]
                        );
                    }
                }
            }
            out.push_str(&rewritten);
            cursor = end + 1;
        }
        out.push_str(&html[cursor..]);
        let _ = bytes;
        out
    }

    pub async fn fetch_progress(&mut self, book_id: &str) -> WereadResult<Option<ReadPosition>> {
        let out = self
            .web_get("/web/book/getProgress", &[("bookId", book_id.to_string())])
            .await?;
        let Some(book) = out.get("book") else {
            return Ok(None);
        };
        let uid = book.get("chapterUid").and_then(Value::as_i64).unwrap_or(0);
        if uid == 0 {
            return Ok(None);
        }
        Ok(Some(ReadPosition {
            chapter_uid: uid,
            chapter_idx: 0,
            offset: book.get("chapterOffset").and_then(Value::as_i64).unwrap_or(0),
            summary: String::new(),
            progress: book.get("progress").and_then(Value::as_f64).unwrap_or(0.0),
        }))
    }

    async fn reader_token(&mut self) -> WereadResult<String> {
        if !self.state.reader_token.is_empty() {
            return Ok(self.state.reader_token.clone());
        }
        let out = self.web_get("/web/getConfig", &[]).await?;
        let token = out
            .get("token")
            .and_then(Value::as_str)
            .or_else(|| out.pointer("/data/token").and_then(Value::as_str))
            .unwrap_or_default()
            .to_string();
        if !token.is_empty() {
            self.state.reader_token = token.clone();
            let _ = self.save_state();
        }
        Ok(token)
    }

    pub async fn upload_progress(
        &mut self,
        book_id: &str,
        pos: &ReadPosition,
        read_seconds: i64,
    ) -> WereadResult<()> {
        let token = self.reader_token().await?;
        let ts = self.server_now();
        let now = ts / 1000;
        let rn = (now_millis().unsigned_abs() % 1000) as i64;
        let mut body: BTreeMap<String, Value> = BTreeMap::new();
        body.insert("appId".into(), json!(app_id_for(UA)));
        body.insert("b".into(), json!(encode_e(book_id)));
        body.insert("c".into(), json!(encode_e(&pos.chapter_uid.to_string())));
        body.insert("ci".into(), json!(pos.chapter_idx));
        body.insert("co".into(), json!(pos.offset));
        body.insert("sm".into(), json!(pos.summary));
        body.insert("pr".into(), json!(pos.progress));
        body.insert("rt".into(), json!(read_seconds));
        body.insert("ts".into(), json!(ts));
        body.insert("rn".into(), json!(rn));
        body.insert("sg".into(), json!(sha256_hex(&format!("{ts}{rn}{token}"))));
        body.insert("ct".into(), json!(now));
        body.insert("ps".into(), json!(encode_e(&now.to_string())));
        body.insert("pc".into(), json!(encode_e(&now.to_string())));
        let strs = body
            .iter()
            .map(|(k, v)| {
                let s = match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                (k.clone(), s)
            })
            .collect::<BTreeMap<_, _>>();
        let sign = chapter_sign(&sorted_qs(&strs));
        let mut map = serde_json::Map::new();
        for (k, v) in body {
            map.insert(k, v);
        }
        map.insert("s".into(), json!(sign));
        let out = self
            .web_post("/web/book/read", &Value::Object(map))
            .await?;
        if out.get("succ").and_then(Value::as_i64) != Some(1)
            && out.get("succ").and_then(Value::as_bool) != Some(true)
        {
            return Err(WereadError::new(-1, "阅读进度未被微信读书接受"));
        }
        Ok(())
    }
}

pub fn app_id_for(ua: &str) -> String {
    let mut digits = String::new();
    for part in ua.split(' ').take(12) {
        digits.push(char::from(b'0' + (part.chars().count() % 10) as u8));
    }
    let mut h: i64 = 0;
    for ch in ua.encode_utf16() {
        h = (131 * h + ch as i64) & 0x7fff_ffff;
    }
    format!("wb{digits}h{h}")
}

fn find_tag_end(s: &str) -> Option<usize> {
    let mut quote = None;
    for (i, ch) in s.char_indices() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '>' => return Some(i),
            None => {}
        }
    }
    None
}

/// Returns byte range of the whole `src="..."` attribute and its value.
fn find_src_attr(tag: &str) -> Option<(usize, usize, String)> {
    let lower = tag.to_ascii_lowercase();
    for attr in ["src", "xlink:href", "href"] {
        let pattern = format!("{attr}=");
        let mut from = 0usize;
        while let Some(rel) = lower[from..].find(&pattern) {
            let at = from + rel;
            let prev = lower[..at].chars().next_back();
            if prev.is_some_and(|c| c.is_ascii_alphanumeric() || c == '-' || c == ':') {
                from = at + pattern.len();
                continue;
            }
            let mut value_at = at + pattern.len();
            let bytes = tag.as_bytes();
            while value_at < bytes.len() && bytes[value_at].is_ascii_whitespace() {
                value_at += 1;
            }
            let quote = *bytes.get(value_at)?;
            if quote != b'"' && quote != b'\'' {
                continue;
            }
            let value_start = value_at + 1;
            let value_end = tag[value_start..].find(quote as char)? + value_start;
            let value = tag[value_start..value_end].trim().to_string();
            return Some((at, value_end + 1, value));
        }
    }
    None
}

fn guess_image_ext(url: &str, data: &[u8]) -> &'static str {
    let path = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    for ext in ["jpg", "jpeg", "png", "gif", "webp", "svg"] {
        if path.ends_with(&format!(".{ext}")) {
            return if ext == "jpeg" { "jpg" } else { ext };
        }
    }
    if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        "png"
    } else if data.starts_with(b"GIF") {
        "gif"
    } else if data.len() > 12 && &data[8..12] == b"WEBP" {
        "webp"
    } else {
        "jpg"
    }
}

fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn extract_body(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let start = lower
        .find("<body")
        .and_then(|i| html[i..].find('>').map(|rel| i + rel + 1))
        .unwrap_or(0);
    let end = lower[start..]
        .rfind("</body>")
        .map(|i| start + i)
        .unwrap_or(html.len());
    html[start..end].to_string()
}

fn text_to_xhtml(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        out.push_str("<p>");
        out.push_str(&escape_xml(line));
        out.push_str("</p>\n");
    }
    if out.is_empty() {
        out.push_str("<p></p>");
    }
    out
}


// ---------- lazy online book source ----------

/// Request passed from the desktop opening worker to the online reader opener.
#[derive(Debug, Clone)]
pub struct WereadOpenRequest {
    /// WeRead data directory containing `state.json` and `mapping.json`.
    pub root: PathBuf,
    /// Raw WeRead book id.
    pub book_id: String,
}

#[derive(Debug, Clone)]
struct OnlineChapterContent {
    body: String,
    images: Vec<(String, Vec<u8>)>,
}

fn in_worker_thread<T: Send + 'static>(
    task: impl FnOnce() -> WereadResult<T> + Send + 'static,
) -> WereadResult<T> {
    std::thread::spawn(task)
        .join()
        .map_err(|_| WereadError::new(-1, "微信读书在线章节加载线程异常退出"))?
}

fn runtime_block_on<T>(future: impl std::future::Future<Output = WereadResult<T>>) -> WereadResult<T> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| WereadError::new(-1, format!("无法启动微信读书网络线程：{e}")))?;
    runtime.block_on(future)
}

async fn fetch_online_chapter_content(
    root: &Path,
    book_id: &str,
    format: &str,
    meta: &ChapterMeta,
) -> WereadResult<OnlineChapterContent> {
    let mut client = WereadClient::new(root)?;
    let (plain, preview) = client
        .read_chapter(book_id, meta.chapter_uid, format, meta.word_count)
        .await?;
    if plain.err_code != 0 {
        return Ok(OnlineChapterContent {
            body: format!(
                "<p class=\"weread-locked\">本章暂不可读（微信读书返回错误码 {}），请稍后在微信读书中重试。</p>",
                plain.err_code
            ),
            images: Vec::new(),
        });
    }
    let is_txt = format == "txt";
    let source = if is_txt { &plain.text } else { &plain.html };
    if plain.empty || source.is_empty() {
        return Ok(OnlineChapterContent {
            body: "<p class=\"weread-locked\">本章暂不可读或尚未解锁。</p>".into(),
            images: Vec::new(),
        });
    }
    let mut images = BTreeMap::new();
    let body = if is_txt || preview || !plain.html.contains('<') {
        text_to_xhtml(source)
    } else {
        let inner = extract_body(&plain.html);
        client.rewrite_images(&inner, &mut images).await
    };
    Ok(OnlineChapterContent {
        body,
        images: images.into_iter().collect(),
    })
}

/// Fully prepared online WeRead book. Chapter bodies and images are not
/// downloaded here; `source()` loads each one on demand.
pub struct WereadOnlineBook {
    pub raw_book_id: String,
    pub publication_id: String,
    pub info: BookInfo,
    pub chapters: Vec<ChapterMeta>,
    pub cover: Option<Vec<u8>>,
    pub progress: Option<ReadPosition>,
    source: std::sync::Arc<WereadOnlineSource>,
}

impl WereadOnlineBook {
    /// Resolve book info, TOC, cover and remote progress on a worker thread.
    pub fn load(root: &Path, book_id: &str) -> WereadResult<Self> {
        let root = root.to_path_buf();
        let book_id = book_id.to_string();
        let worker_root = root.clone();
        let worker_book_id = book_id.clone();
        let loaded: (BookInfo, Vec<ChapterMeta>, Option<Vec<u8>>, Option<ReadPosition>) = in_worker_thread(move || {
            runtime_block_on(async move {
                let mut client = WereadClient::new(&worker_root)?;
                let info = client.fetch_book_info(&worker_book_id).await?;
                let chapters = client.fetch_chapter_infos(&worker_book_id).await?;
                if chapters.is_empty() {
                    return Err(WereadError::new(-1, "没有获取到这本书的目录"));
                }
                let cover = client.fetch_bytes(&info.cover).await;
                let progress = client.fetch_progress(&worker_book_id).await.ok().flatten();
                Ok((info, chapters, cover, progress))
            })
        })?;
        let (info, chapters, cover, progress) = loaded;
        let publication_id = format!("weread-{book_id}");
        let source = std::sync::Arc::new(WereadOnlineSource::new(
            root,
            book_id.clone(),
            publication_id.clone(),
            &info,
            &chapters,
            cover.clone(),
        )?);
        Ok(Self {
            raw_book_id: book_id,
            publication_id,
            info,
            chapters,
            cover,
            progress,
            source,
        })
    }

    pub fn source(&self) -> std::sync::Arc<dyn rebook_publication::BookSource> {
        self.source.clone()
    }

    /// Mapping entry used by progress upload to translate chapter indexes to
    /// WeRead chapter UIDs. It stores only metadata, never book content.
    pub fn mapping(&self) -> WereadBookMapping {
        let title = if self.info.title.trim().is_empty() {
            format!("微信读书 {}", self.raw_book_id)
        } else {
            self.info.title.clone()
        };
        WereadBookMapping {
            book_id: self.raw_book_id.clone(),
            title,
            chapter_uids: self.chapters.iter().map(|c| c.chapter_uid).collect(),
        }
    }

    /// Locator restored from WeRead's own reading progress.
    pub fn remote_locator(&self) -> Option<rebook_publication::LocatorV1> {
        let position = self.progress.as_ref()?;
        let index = self
            .chapters
            .iter()
            .position(|c| c.chapter_uid == position.chapter_uid)?;
        let href = rebook_publication::PublicationUrl::parse(&format!("chapter_{index}.xhtml")).ok()?;
        let mut locator = rebook_publication::LocatorV1::at_start(
            rebook_publication::PublicationId::new(self.publication_id.clone()).ok()?,
            href,
        );
        let words = self.chapters[index].word_count.max(1) as f64;
        let within = (position.offset.max(0) as f64 / words).clamp(0.0, 1.0);
        locator.progression = Some(within);
        locator.total_progression = Some((position.progress / 100.0).clamp(0.0, 1.0));
        Some(locator)
    }
}

/// Saves the online book mapping metadata under `<weread_data_dir>/mapping.json`.
pub fn save_online_mapping(root: &Path, publication_id: &str, mapping: &WereadBookMapping) {
    let _ = std::fs::create_dir_all(root);
    let path = root.join("mapping.json");
    let mut all: BTreeMap<String, WereadBookMapping> = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    all.insert(publication_id.to_string(), mapping.clone());
    if let Ok(bytes) = serde_json::to_vec_pretty(&all) {
        let tmp = root.join("mapping.json.tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

struct WereadOnlineSource {
    root: PathBuf,
    raw_book_id: String,
    format: String,
    book: rebook_publication::Book,
    chapters: Vec<ChapterMeta>,
    cache: std::sync::Mutex<BTreeMap<usize, rebook_publication::Section>>,
    resources: std::sync::Mutex<BTreeMap<String, std::sync::Arc<[u8]>>>,
}

impl WereadOnlineSource {
    fn new(
        root: PathBuf,
        raw_book_id: String,
        publication_id: String,
        info: &BookInfo,
        chapters: &[ChapterMeta],
        cover: Option<Vec<u8>>,
    ) -> WereadResult<Self> {
        use rebook_publication::{Book, Metadata, PublicationId, PublicationUrl, SpineItem, SpineItemId, TocEntry};
        let mut sections = Vec::with_capacity(chapters.len());
        let mut toc = Vec::with_capacity(chapters.len());
        for (index, meta) in chapters.iter().enumerate() {
            let href = format!("chapter_{index}.xhtml");
            let url = PublicationUrl::parse(&href)
                .map_err(|e| WereadError::new(-1, format!("无效的章节地址：{e}")))?;
            sections.push(SpineItem {
                id: SpineItemId::new(format!("chapter_{index}"))
                    .map_err(|e| WereadError::new(-1, e.to_string()))?,
                href: url.clone(),
                media_type: "application/xhtml+xml".into(),
                linear: true,
                properties: Vec::new(),
            });
            let label = if meta.title.trim().is_empty() {
                format!("第 {} 章", index + 1)
            } else {
                meta.title.trim().to_string()
            };
            toc.push(TocEntry { label, href: Some(url), children: Vec::new() });
        }
        let authors = if info.author.trim().is_empty() {
            Vec::new()
        } else {
            info.author
                .split(['/', '、', ','])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        };
        let title = if info.title.trim().is_empty() {
            format!("微信读书 {raw_book_id}")
        } else {
            info.title.clone()
        };
        let cover_url = cover
            .as_ref()
            .and_then(|_| PublicationUrl::parse("cover.jpg").ok());
        let book = Book {
            id: PublicationId::new(publication_id)
                .map_err(|e| WereadError::new(-1, e.to_string()))?,
            metadata: Metadata {
                title,
                authors,
                languages: vec!["zh-CN".into()],
                layout: rebook_publication::RenditionLayout::Reflowable,
                details: Default::default(),
            },
            cover: cover_url,
            sections,
            table_of_contents: toc,
        };
        let mut resources = BTreeMap::new();
        if let Some(cover) = cover {
            resources.insert("cover.jpg".to_string(), std::sync::Arc::<[u8]>::from(cover));
        }
        Ok(Self {
            root,
            raw_book_id,
            format: info.format.clone(),
            book,
            chapters: chapters.to_vec(),
            cache: std::sync::Mutex::new(BTreeMap::new()),
            resources: std::sync::Mutex::new(resources),
        })
    }

    fn load_section(&self, index: usize) -> Result<rebook_publication::Section, rebook_publication::PublicationError> {
        use rebook_publication::PublicationError;
        if let Some(section) = self
            .cache
            .lock()
            .ok()
            .and_then(|cache| cache.get(&index).cloned())
        {
            return Ok(section);
        }
        let meta = self.chapters.get(index).ok_or_else(|| {
            PublicationError::ResourceNotFound(format!("chapter index {index}"))
        })?;
        let root = self.root.clone();
        let raw_book_id = self.raw_book_id.clone();
        let format = self.format.clone();
        let meta_for_fetch = meta.clone();
        let content: OnlineChapterContent = in_worker_thread(move || {
            runtime_block_on(async move {
                fetch_online_chapter_content(&root, &raw_book_id, &format, &meta_for_fetch).await
            })
        })
        .map_err(|error| PublicationError::Io(error.to_string()))?;
        if let Ok(mut resources) = self.resources.lock() {
            for (name, data) in &content.images {
                resources.insert(format!("images/{name}"), std::sync::Arc::<[u8]>::from(data.clone()));
            }
        }
        let descriptor = self.book.sections.get(index).ok_or_else(|| {
            PublicationError::ResourceNotFound(format!("chapter index {index}"))
        })?;
        let title = if meta.title.trim().is_empty() {
            format!("第 {} 章", index + 1)
        } else {
            meta.title.trim().to_string()
        };
        let xhtml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE html>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xml:lang=\"zh-CN\" lang=\"zh-CN\">\n<head><meta charset=\"utf-8\"/><title>{}</title></head>\n<body>\n{}\n</body>\n</html>\n",
            escape_xml(&title),
            content.body
        );
        let section = rebook_html::parse_section_with_canvas(
            &xhtml,
            descriptor,
            |_| None,
            |_| false,
            |_| None,
            |_| None,
            rebook_html::SectionParseHints {
                embedded: None,
                ignore_body_margins: false,
                note_section: false,
                note_documents: None,
                navigation_documents: &[],
                ancestor_targets: &[],
                heading_targets: &[],
                linked_footnote_document: None,
            },
            None,
        )
        .map_err(|error| PublicationError::InvalidPublication(error.to_string()))?;
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(index, section.clone());
        }
        Ok(section)
    }
}

impl rebook_publication::BookSource for WereadOnlineSource {
    fn book(&self) -> &rebook_publication::Book {
        &self.book
    }

    fn parse_section(&self, index: usize) -> Result<rebook_publication::Section, rebook_publication::PublicationError> {
        self.load_section(index)
    }

    fn resource(&self, href: &rebook_publication::PublicationUrl) -> Result<rebook_publication::Resource, rebook_publication::PublicationError> {
        use rebook_publication::PublicationError;
        let path = href.path();
        let bytes = self
            .resources
            .lock()
            .ok()
            .and_then(|resources| resources.get(path).cloned())
            .ok_or_else(|| PublicationError::ResourceNotFound(path.to_string()))?;
        let media_type = if path.starts_with("images/") || path == "cover.jpg" {
            match path.rsplit('.').next().unwrap_or("") {
                "png" => "image/png",
                "gif" => "image/gif",
                "webp" => "image/webp",
                "svg" => "image/svg+xml",
                _ => "image/jpeg",
            }
        } else {
            "application/octet-stream"
        };
        Ok(rebook_publication::Resource {
            href: href.resource_url(),
            media_type: media_type.into(),
            bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crypto_goldens_match_reader() {
        assert_eq!(encode_e("25802407"), "832322d07189b6a783291eb");
        assert_eq!(encode_e("53"), "d8232f00235d82c8d161fb2");
        assert_eq!(encode_e("54"), "a6832360236a684eceeee20");
        let qs = "b=832322d07189b6a783291eb&c=d8232f00235d82c8d161fb2&ct=1797435085&pc=26732f707ab6ab14g01516c&ps=9d2320107ab6ab14g01486c&r=90345025&sc=0&st=1";
        assert_eq!(chapter_sign(qs), "a6287e40");
        let body = "Pabc123";
        let mut valid = md5_hex(body).to_uppercase();
        valid.push_str(body);
        assert_eq!(chk_strip(&valid), body);
        let mut invalid = "0".repeat(32);
        invalid.push_str(body);
        assert_eq!(chk_strip(&invalid), "");
    }

    #[test]
    fn app_id_matches_expected_shape() {
        let id = app_id_for(UA);
        assert!(id.starts_with("wb"));
        assert!(id.contains('h'));
    }

    fn online_fixture() -> (BookInfo, Vec<ChapterMeta>, Vec<u8>) {
        let info = BookInfo {
            book_id: "123456".into(),
            title: "测试书".into(),
            author: "作者甲/作者乙".into(),
            cover: "https://example.invalid/cover.jpg".into(),
            intro: String::new(),
            format: "epub".into(),
            sold_out: false,
        };
        let chapters = vec![
            ChapterMeta { chapter_uid: 11, chapter_idx: 0, title: "第一章".into(), level: 1, word_count: 1000 },
            ChapterMeta { chapter_uid: 22, chapter_idx: 1, title: "第二章".into(), level: 1, word_count: 2000 },
        ];
        (info, chapters, vec![1, 2, 3, 4])
    }

    #[test]
    fn online_source_builds_lazy_toc_and_cover_resource() {
        use rebook_publication::BookSource;
        let (info, chapters, cover) = online_fixture();
        let source = WereadOnlineSource::new(
            std::path::PathBuf::from("unused"),
            info.book_id.clone(),
            "weread-123456".into(),
            &info,
            &chapters,
            Some(cover.clone()),
        )
        .unwrap();
        assert_eq!(source.book().id.as_str(), "weread-123456");
        assert_eq!(source.book().metadata.title, "测试书");
        assert_eq!(source.book().metadata.authors, vec!["作者甲", "作者乙"]);
        assert_eq!(source.book().sections.len(), 2);
        assert_eq!(source.book().table_of_contents.len(), 2);
        assert_eq!(source.book().table_of_contents[1].label, "第二章");
        assert_eq!(source.book().sections[1].href.path(), "chapter_1.xhtml");
        // The online source must not materialize any files for the book.
        assert!(source.cache.lock().unwrap().is_empty());
        let cover = source.resource(&rebook_publication::PublicationUrl::parse("cover.jpg").unwrap()).unwrap();
        assert_eq!(cover.bytes.as_ref(), &[1, 2, 3, 4]);
        assert_eq!(cover.media_type, "image/jpeg");
    }

    #[test]
    fn online_locator_follows_weread_progress_and_mapping() {
        let (info, chapters, cover) = online_fixture();
        let source = std::sync::Arc::new(
            WereadOnlineSource::new(
                std::path::PathBuf::from("unused"),
                info.book_id.clone(),
                "weread-123456".into(),
                &info,
                &chapters,
                Some(cover),
            )
            .unwrap(),
        );
        let book = WereadOnlineBook {
            raw_book_id: info.book_id.clone(),
            publication_id: "weread-123456".into(),
            info,
            chapters,
            cover: Some(vec![1, 2, 3, 4]),
            progress: Some(ReadPosition {
                chapter_uid: 22,
                chapter_idx: 1,
                offset: 500,
                summary: String::new(),
                progress: 60.0,
            }),
            source,
        };
        let locator = book.remote_locator().unwrap();
        assert_eq!(locator.href.path(), "chapter_1.xhtml");
        assert_eq!(locator.progression, Some(0.25));
        assert_eq!(locator.total_progression, Some(0.6));
        let mapping = book.mapping();
        assert_eq!(mapping.book_id, "123456");
        assert_eq!(mapping.chapter_uids, vec![11, 22]);
        assert!(mapping.title.is_empty() || mapping.title == "测试书");
    }

    #[test]
    fn online_mapping_is_stored_as_metadata_only() {
        let dir = tempfile::tempdir().unwrap();
        let (info, chapters, cover) = online_fixture();
        let source = std::sync::Arc::new(
            WereadOnlineSource::new(
                dir.path().to_path_buf(),
                info.book_id.clone(),
                "weread-123456".into(),
                &info,
                &chapters,
                Some(cover),
            )
            .unwrap(),
        );
        let book = WereadOnlineBook {
            raw_book_id: info.book_id.clone(),
            publication_id: "weread-123456".into(),
            info,
            chapters,
            cover: None,
            progress: None,
            source,
        };
        save_online_mapping(dir.path(), &book.publication_id, &book.mapping());
        let entries: BTreeMap<String, WereadBookMapping> =
            serde_json::from_slice(&std::fs::read(dir.path().join("mapping.json")).unwrap()).unwrap();
        assert_eq!(entries["weread-123456"].book_id, "123456");
        assert_eq!(entries["weread-123456"].chapter_uids, vec![11, 22]);
        // Only metadata is written; no book content or EPUB file is created.
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["mapping.json".to_string()]);
    }

}