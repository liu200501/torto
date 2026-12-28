//! 移动端微信读书能力：登录（扫码/Cookie）、书架/搜索、下载导入、阅读进度回传。

use crate::{MobileCore, Result, error, work};
use rebook_app_core::library::{LocalLibrary, RemoteLibraryBook};
use rebook_app_core::weread::{
    self as core_weread, ReadPosition, WereadBookMapping, WereadClient,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

async fn in_runtime<T: Send + 'static>(
    future: impl std::future::Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    crate::runtime().spawn(future).await.map_err(error)?
}

#[derive(Clone, uniffi::Record)]
pub struct WereadAuth {
    pub signed_in: bool,
    pub account: String,
    pub vid: String,
}

#[derive(Clone, uniffi::Record)]
pub struct WereadQr {
    pub uid: String,
    pub url: String,
    /// 由 Rust 端直接生成好的二维码 PNG，端上无需再引入二维码库。
    pub png: Vec<u8>,
    pub expires_in_sec: u64,
}

#[derive(Clone, uniffi::Record)]
pub struct WereadQrPoll {
    /// waiting / confirmed / expired / failed
    pub status: String,
    pub message: String,
    pub account: String,
}

#[derive(Clone, uniffi::Record)]
pub struct WereadShelfItem {
    pub book_id: String,
    pub title: String,
    pub author: String,
    pub cover: String,
    pub read_progress: i32,
    pub finished: bool,
}

#[derive(Clone, uniffi::Record)]
pub struct WereadImportReport {
    pub title: String,
    pub local_book_id: String,
    pub chapters_imported: u32,
    pub locked_chapters: u32,
    pub already_exists: bool,
}

#[derive(Clone, uniffi::Record)]
pub struct WereadProgressInfo {
    pub chapter_uid: i64,
    pub chapter_idx: i64,
    pub progress: f64,
    pub summary: String,
}

fn weread_root(root: &Path) -> PathBuf {
    root.join("weread")
}

fn load_mapping(root: &Path) -> BTreeMap<String, WereadBookMapping> {
    std::fs::read(root.join("mapping.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_mapping(root: &Path, mapping: &BTreeMap<String, WereadBookMapping>) {
    if std::fs::create_dir_all(root).is_err() {
        return;
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(mapping) {
        let _ = std::fs::write(root.join("mapping.json"), bytes);
    }
}

fn qr_png(text: &str) -> Result<Vec<u8>> {
    let code = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Low)
        .map_err(|e| error(e.to_string()))?;
    let modules = code.size();
    let quiet = 4;
    let scale = 8;
    let side = (modules + quiet * 2) * scale;
    let mut image = image::GrayImage::new(side as u32, side as u32);
    for y in 0..side {
        for x in 0..side {
            let mx = x / scale - quiet;
            let my = y / scale - quiet;
            let dark = mx >= 0
                && my >= 0
                && mx < modules
                && my < modules
                && code.get_module(mx, my);
            image.put_pixel(x as u32, y as u32, image::Luma([if dark { 0 } else { 255 }]));
        }
    }
    let mut out = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut out, image::ImageFormat::Png)
        .map_err(error)?;
    Ok(out.into_inner())
}

#[uniffi::export]
impl MobileCore {
    pub async fn weread_status(self: Arc<Self>) -> Result<WereadAuth> {
        let root = weread_root(&self.root);
        in_runtime(async move {
            let mut client = WereadClient::new(root).map_err(error)?;
            let status = client.auth_status().await;
            Ok(WereadAuth {
                signed_in: status.signed_in,
                account: status.account,
                vid: status.vid,
            })
        })
        .await
    }

    pub async fn weread_import_cookie(self: Arc<Self>, raw: String) -> Result<WereadAuth> {
        let root = weread_root(&self.root);
        in_runtime(async move {
            let mut client = WereadClient::new(root).map_err(error)?;
            client.import_cookie(&raw).map_err(error)?;
            let status = client.auth_status().await;
            Ok(WereadAuth {
                signed_in: status.signed_in,
                account: status.account,
                vid: status.vid,
            })
        })
        .await
    }

    pub async fn weread_start_qr(self: Arc<Self>) -> Result<WereadQr> {
        let root = weread_root(&self.root);
        let qr = in_runtime(async move {
            let mut client = WereadClient::new(root).map_err(error)?;
            client.login_start().await.map_err(error)
        })
        .await?;
        let png = qr_png(&qr.url)?;
        Ok(WereadQr {
            uid: qr.uid,
            url: qr.url,
            png,
            expires_in_sec: qr.expires_in_sec,
        })
    }

    pub async fn weread_poll_qr(self: Arc<Self>, uid: String) -> Result<WereadQrPoll> {
        let root = weread_root(&self.root);
        in_runtime(async move {
            let mut client = WereadClient::new(root).map_err(error)?;
            let poll = client.login_poll(&uid).await.map_err(error)?;
            Ok(WereadQrPoll {
                status: poll.status.to_string(),
                message: poll.message,
                account: poll.account,
            })
        })
        .await
    }

    pub async fn weread_logout(self: Arc<Self>) -> Result<()> {
        let root = weread_root(&self.root);
        in_runtime(async move {
            let mut client = WereadClient::new(root).map_err(error)?;
            client.logout().map_err(error)
        })
        .await
    }

    pub async fn weread_shelf(self: Arc<Self>) -> Result<Vec<WereadShelfItem>> {
        let root = weread_root(&self.root);
        in_runtime(async move {
            let mut client = WereadClient::new(root).map_err(error)?;
            let books = client.fetch_shelf().await.map_err(error)?;
            Ok(books
                .into_iter()
                .map(|b| WereadShelfItem {
                    book_id: b.book_id,
                    title: b.title,
                    author: b.author,
                    cover: b.cover,
                    read_progress: b.read_progress,
                    finished: b.finished != 0,
                })
                .collect())
        })
        .await
    }

    pub async fn weread_search(self: Arc<Self>, query: String) -> Result<Vec<WereadShelfItem>> {
        let root = weread_root(&self.root);
        in_runtime(async move {
            let mut client = WereadClient::new(root).map_err(error)?;
            let books = client.search_books(&query, 20, 0).await.map_err(error)?;
            Ok(books
                .into_iter()
                .map(|b| WereadShelfItem {
                    book_id: b.book_id,
                    title: b.title,
                    author: b.author,
                    cover: b.cover,
                    read_progress: 0,
                    finished: false,
                })
                .collect())
        })
        .await
    }

    /// 下载并导入本地书库，返回导入后的本地书籍 id，随后刷新书架即可看到新书。
    pub async fn weread_download_book(
        self: Arc<Self>,
        book_id: String,
    ) -> Result<WereadImportReport> {
        let root = weread_root(&self.root);
        let book = in_runtime(async move {
            let mut client = WereadClient::new(root).map_err(error)?;
            client.download_book(&book_id).await.map_err(error)
        })
        .await?;
        let owner = self.clone();
        let digest = core_weread::sha256_bytes_hex(&book.epub);
        let title = if book.info.title.trim().is_empty() {
            format!("微信读书 {}", book.info.book_id)
        } else {
            book.info.title.clone()
        };
        let authors: Vec<String> = book
            .info
            .author
            .split(['/', '、', ','])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let imported = {
            let digest = digest.clone();
            let title = title.clone();
            let authors = authors.clone();
            let epub = book.epub.clone();
            let cover = book.cover.clone();
            let weread_id = book.info.book_id.clone();
            work(move || {
                let _guard = owner.library_lock.lock().map_err(error)?;
                let mut library =
                    LocalLibrary::load_from(owner.root.join("library")).map_err(error)?;
                let added = library
                    .import_remote(RemoteLibraryBook {
                        id: digest.clone(),
                        title: title.clone(),
                        authors,
                        file_name: format!("weread_{weread_id}.epub"),
                        content_sha256: digest.clone(),
                        added_at: std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0),
                        content: epub,
                        cover,
                    })
                    .map_err(error)?;
                let store = crate::services::store()?;
                for item in library.books() {
                    let _ = store.register_book_if_missing(&item.id);
                }
                if added {
                    crate::cloud::library_changed(&owner)?;
                }
                let mapping_root = weread_root(&owner.root);
                let mut mapping = load_mapping(&mapping_root);
                mapping.insert(
                    digest.clone(),
                    WereadBookMapping {
                        book_id: weread_id.clone(),
                        title: title.clone(),
                        chapter_uids: book.chapter_uids.clone(),
                    },
                );
                save_mapping(&mapping_root, &mapping);
                Ok(added)
            })
            .await?
        };
        Ok(WereadImportReport {
            title,
            local_book_id: digest,
            chapters_imported: book.chapters_imported as u32,
            locked_chapters: book.locked_chapters as u32,
            already_exists: !imported,
        })
    }

    pub async fn weread_book_progress(
        self: Arc<Self>,
        book_id: String,
    ) -> Result<Option<WereadProgressInfo>> {
        let root = weread_root(&self.root);
        in_runtime(async move {
            let mut client = WereadClient::new(root).map_err(error)?;
            let position = client.fetch_progress(&book_id).await.map_err(error)?;
            Ok(position.map(|p| WereadProgressInfo {
                chapter_uid: p.chapter_uid,
                chapter_idx: p.chapter_idx,
                progress: p.progress,
                summary: p.summary,
            }))
        })
        .await
    }
}

fn has_weread_login(root: &Path) -> bool {
    let state: serde_json::Value = std::fs::read(root.join("state.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(serde_json::Value::Null);
    state
        .get("cookies")
        .and_then(|v| v.as_object())
        .is_some_and(|c| {
            c.contains_key("wr_vid") || c.contains_key("wr_skey") || c.contains_key("wr_name")
        })
}

/// 移动端保存阅读进度后调用：若该书来自微信读书，异步把进度回传。
pub(crate) fn spawn_progress_upload(
    library_book_id: &str,
    locator: &rebook_publication::LocatorV1,
) {
    let Some(app_root) = rebook_app_core::environment::paths().map(|p| p.data_dir().to_path_buf()) else {
        return;
    };
    let root = weread_root(&app_root);
    let mapping = load_mapping(&root);
    let Some(entry) = mapping.get(library_book_id).cloned() else {
        return;
    };
    if !has_weread_login(&root) {
        return;
    }
    let path = locator.href.path();
    let file_name = path.rsplit('/').next().unwrap_or(path);
    let Some(stem) = file_name
        .strip_prefix("chapter_")
        .and_then(|rest| rest.split('.').next())
        .and_then(|digits| digits.parse::<usize>().ok())
    else {
        return;
    };
    let Some(&chapter_uid) = entry.chapter_uids.get(stem) else {
        return;
    };
    let offset = locator
        .source
        .as_ref()
        .map(|range| range.start.text_offset as i64)
        .unwrap_or(0);
    let summary = locator
        .text
        .as_ref()
        .map(|quote| {
            let h: String = quote.highlight.trim().chars().take(40).collect();
            format!("“{h}”")
        })
        .unwrap_or_default();
    let progress = locator
        .total_progression
        .or(locator.progression)
        .unwrap_or(0.0)
        .clamp(0.0, 1.0)
        * 100.0;
    let position = ReadPosition {
        chapter_uid,
        chapter_idx: (stem + 1) as i64,
        offset,
        summary,
        progress,
    };
    crate::runtime().spawn(async move {
        if let Ok(mut client) = WereadClient::new(&root) {
            let _ = client.upload_progress(&entry.book_id, &position, 0).await;
        }
    });
}
