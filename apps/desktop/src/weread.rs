//! 桌面端微信读书面板：扫码/Cookie 登录、书架与搜索、下载导入本地书库、阅读进度回传。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rebook_app_core::library::RemoteLibraryBook;
use rebook_app_core::weread::{
    AuthStatus, DownloadedBook, LoginPoll, QrLogin, ReadPosition, SearchBook, ShelfBook,
    WereadBookMapping, WereadClient, WereadError, sha256_bytes_hex,
};

use crate::shelf::ShelfFeature;

fn data_root() -> Option<PathBuf> {
    rebook_app_core::environment::paths().map(|paths| paths.data_dir().join("weread"))
}

fn load_mapping(root: &Path) -> BTreeMap<String, WereadBookMapping> {
    std::fs::read(root.join("mapping.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_mapping(root: &Path, mapping: &BTreeMap<String, WereadBookMapping>) {
    if let Err(error) = std::fs::create_dir_all(root) {
        tracing::warn!(%error, "failed to create weread directory");
        return;
    }
    match serde_json::to_vec_pretty(mapping) {
        Ok(bytes) => {
            if let Err(error) = std::fs::write(root.join("mapping.json"), bytes) {
                tracing::warn!(%error, "failed to write weread mapping");
            }
        }
        Err(error) => tracing::warn!(%error, "failed to encode weread mapping"),
    }
}

fn error_text(error: WereadError) -> String {
    error.to_string()
}

enum Outcome {
    Status(Result<AuthStatus, String>),
    LoginStart(Result<QrLogin, String>),
    LoginPoll(String, Result<LoginPoll, String>),
    Shelf(Result<Vec<ShelfBook>, String>),
    Search(Result<Vec<SearchBook>, String>),
    Downloaded(Result<DownloadedBook, String>),
    Progress(Result<Option<ReadPosition>, String>),
    LoggedOut(Result<(), String>),
}

enum Task {
    Status,
    LoginStart,
    LoginPoll(String),
    Shelf,
    Search(String),
    Download(String),
    FetchProgress(String),
    Logout,
}

fn run_task(root: &Path, task: Task) -> Outcome {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let message = format!("无法启动网络线程：{error}");
            return match task {
                Task::Status => Outcome::Status(Err(message)),
                Task::LoginStart => Outcome::LoginStart(Err(message)),
                Task::LoginPoll(uid) => Outcome::LoginPoll(uid, Err(message)),
                Task::Shelf => Outcome::Shelf(Err(message)),
                Task::Search(_) => Outcome::Search(Err(message)),
                Task::Download(_) => Outcome::Downloaded(Err(message)),
                Task::FetchProgress(_) => Outcome::Progress(Err(message)),
                Task::Logout => Outcome::LoggedOut(Err(message)),
            };
        }
    };
    runtime.block_on(async move {
        let mut client = match WereadClient::new(root) {
            Ok(client) => client,
            Err(error) => return fail_outcome(task, error_text(error)),
        };
        match task {
            Task::Status => Outcome::Status(Ok(client.auth_status().await)),
            Task::LoginStart => Outcome::LoginStart(client.login_start().await.map_err(error_text)),
            Task::LoginPoll(uid) => {
                let result = client.login_poll(&uid).await.map_err(error_text);
                Outcome::LoginPoll(uid, result)
            }
            Task::Shelf => Outcome::Shelf(client.fetch_shelf().await.map_err(error_text)),
            Task::Search(query) => {
                Outcome::Search(client.search_books(&query, 20, 0).await.map_err(error_text))
            }
            Task::Download(book_id) => {
                Outcome::Downloaded(client.download_book(&book_id).await.map_err(error_text))
            }
            Task::FetchProgress(book_id) => {
                Outcome::Progress(client.fetch_progress(&book_id).await.map_err(error_text))
            }
            Task::Logout => Outcome::LoggedOut(client.logout().map_err(error_text)),
        }
    })
}

fn fail_outcome(task: Task, message: String) -> Outcome {
    match task {
        Task::Status => Outcome::Status(Err(message)),
        Task::LoginStart => Outcome::LoginStart(Err(message)),
        Task::LoginPoll(uid) => Outcome::LoginPoll(uid, Err(message)),
        Task::Shelf => Outcome::Shelf(Err(message)),
        Task::Search(_) => Outcome::Search(Err(message)),
        Task::Download(_) => Outcome::Downloaded(Err(message)),
        Task::FetchProgress(_) => Outcome::Progress(Err(message)),
        Task::Logout => Outcome::LoggedOut(Err(message)),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Shelf,
    Search,
}

pub(crate) struct WereadFeature {
    root: Option<PathBuf>,
    open: bool,
    started: bool,
    busy: bool,
    status: String,
    cookie_input: String,
    signed_in: bool,
    account: String,
    qr: Option<QrLogin>,
    last_qr_poll: Option<Instant>,
    shelf: Vec<ShelfBook>,
    tab: Tab,
    search_query: String,
    search: Vec<SearchBook>,
    downloading: Option<String>,
    mapping: BTreeMap<String, WereadBookMapping>,
    tx: Sender<Outcome>,
    rx: Receiver<Outcome>,
    pending: std::sync::Arc<AtomicUsize>,
}

impl WereadFeature {
    pub(crate) fn new() -> Self {
        let root = data_root();
        let mapping = root
            .as_deref()
            .map(load_mapping)
            .unwrap_or_default();
        let (tx, rx) = mpsc::channel();
        Self {
            root,
            open: false,
            started: false,
            busy: false,
            status: String::new(),
            cookie_input: String::new(),
            signed_in: false,
            account: String::new(),
            qr: None,
            last_qr_poll: None,
            shelf: Vec::new(),
            tab: Tab::Shelf,
            search_query: String::new(),
            search: Vec::new(),
            downloading: None,
            mapping,
            tx,
            rx,
            pending: std::sync::Arc::new(AtomicUsize::new(0)),
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    pub(crate) fn open(&mut self) {
        self.open = true;
        if !self.started {
            self.started = true;
            self.send(Task::Status);
        }
    }

    fn send(&mut self, task: Task) {
        let Some(root) = self.root.clone() else {
            self.status = "无法定位应用数据目录".to_string();
            return;
        };
        let tx = self.tx.clone();
        let pending = self.pending.clone();
        pending.fetch_add(1, Ordering::SeqCst);
        self.busy = true;
        std::thread::spawn(move || {
            let outcome = run_task(&root, task);
            // 发送失败只可能是界面已经关闭，可安全忽略。
            let _ = tx.send(outcome);
            pending.fetch_sub(1, Ordering::SeqCst);
        });
    }

    fn poll_tasks(&mut self, shelf: &mut ShelfFeature) {
        while let Ok(outcome) = self.rx.try_recv() {
            match outcome {
                Outcome::Status(Ok(status)) => {
                    self.signed_in = status.signed_in;
                    self.account = if status.account.is_empty() {
                        status.vid
                    } else {
                        status.account
                    };
                    if self.signed_in {
                        self.status = "已登录，正在同步书架…".to_string();
                        self.send(Task::Shelf);
                    } else {
                        self.status = "尚未登录，请扫码或粘贴 Cookie".to_string();
                    }
                }
                Outcome::Status(Err(error)) => self.status = format!("读取登录状态失败：{error}"),
                Outcome::LoginStart(Ok(qr)) => {
                    self.status = "请使用微信扫码并在手机上确认".to_string();
                    self.qr = Some(qr);
                    self.last_qr_poll = None;
                }
                Outcome::LoginStart(Err(error)) => {
                    self.qr = None;
                    self.status = format!("获取登录二维码失败：{error}");
                }
                Outcome::LoginPoll(uid, Ok(poll)) => {
                    if poll.status == "confirmed" {
                        self.qr = None;
                        self.signed_in = true;
                        self.account = poll.account;
                        self.status = "登录成功，正在同步书架…".to_string();
                        self.send(Task::Shelf);
                    } else if poll.status == "waiting" {
                        self.status = if poll.message.is_empty() {
                            "等待扫码确认…".to_string()
                        } else {
                            poll.message
                        };
                        let _ = uid;
                    } else {
                        self.qr = None;
                        self.status = if poll.message.is_empty() {
                            "二维码已过期，请重新获取".to_string()
                        } else {
                            poll.message
                        };
                    }
                }
                Outcome::LoginPoll(_, Err(error)) => {
                    self.last_qr_poll = Some(Instant::now());
                    self.status = format!("扫码状态查询失败：{error}");
                }
                Outcome::Shelf(Ok(books)) => {
                    self.shelf = books;
                    self.status = format!("书架已同步，共 {} 本", self.shelf.len());
                    self.tab = Tab::Shelf;
                }
                Outcome::Shelf(Err(error)) => self.status = format!("同步书架失败：{error}"),
                Outcome::Search(Ok(books)) => {
                    self.search = books;
                    self.status = format!("搜索完成，共 {} 条结果", self.search.len());
                    self.tab = Tab::Search;
                }
                Outcome::Search(Err(error)) => self.status = format!("搜索失败：{error}"),
                Outcome::Downloaded(Ok(book)) => {
                    self.downloading = None;
                    self.import_downloaded(shelf, book);
                }
                Outcome::Downloaded(Err(error)) => {
                    self.downloading = None;
                    self.status = format!("下载失败：{error}");
                }
                Outcome::Progress(Ok(Some(position))) => {
                    self.status = format!(
                        "微信读书进度：{:.1}%（第 {} 章）",
                        position.progress, position.chapter_idx
                    );
                }
                Outcome::Progress(Ok(None)) => self.status = "这本书在微信读书暂无进度".to_string(),
                Outcome::Progress(Err(error)) => self.status = format!("查询进度失败：{error}"),
                Outcome::LoggedOut(Ok(())) => {
                    self.signed_in = false;
                    self.account.clear();
                    self.shelf.clear();
                    self.search.clear();
                    self.qr = None;
                    self.status = "已退出登录".to_string();
                }
                Outcome::LoggedOut(Err(error)) => self.status = format!("退出登录失败：{error}"),
            }
        }
        self.busy = self.pending.load(Ordering::SeqCst) > 0;
    }

    fn import_downloaded(&mut self, shelf: &mut ShelfFeature, book: DownloadedBook) {
        let digest = sha256_bytes_hex(&book.epub);
        let authors = if book.info.author.trim().is_empty() {
            Vec::new()
        } else {
            book.info
                .author
                .split(['/', '、', ','])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        };
        let title = if book.info.title.trim().is_empty() {
            format!("微信读书 {}", book.info.book_id)
        } else {
            book.info.title.clone()
        };
        let added_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let remote = RemoteLibraryBook {
            id: digest.clone(),
            title: title.clone(),
            authors,
            file_name: format!("weread_{}.epub", book.info.book_id),
            content_sha256: digest.clone(),
            added_at,
            content: book.epub.clone(),
            cover: book.cover.clone(),
        };
        match shelf.import_weread_book(remote) {
            Ok(added) => {
                if let Some(root) = &self.root {
                    self.mapping.insert(
                        digest.clone(),
                        WereadBookMapping {
                            book_id: book.info.book_id.clone(),
                            title: title.clone(),
                            chapter_uids: book.chapter_uids.clone(),
                        },
                    );
                    save_mapping(root, &self.mapping);
                }
                self.status = if added {
                    format!(
                        "已导入《{title}》（{} 章，跳过 {} 个未解锁章节）",
                        book.chapters_imported, book.locked_chapters
                    )
                } else {
                    format!("《{title}》已在本地书库中，无需重复导入")
                };
            }
            Err(error) => {
                self.status = format!("导入本地书库失败：{error}");
            }
        }
    }

    pub(crate) fn show(&mut self, ctx: &egui::Context, shelf: &mut ShelfFeature) {
        self.poll_tasks(shelf);
        if !self.open {
            return;
        }
        if self.root.is_none() {
            self.open = false;
            return;
        }
        // 等待扫码确认时定时轮询。
        if let Some(qr) = self.qr.clone()
            && !self.busy
            && self
                .last_qr_poll
                .map_or(true, |at| at.elapsed() >= Duration::from_millis(1200))
        {
            self.last_qr_poll = Some(Instant::now());
            self.send(Task::LoginPoll(qr.uid.clone()));
        }
        if self.qr.is_some() {
            ctx.request_repaint_after(Duration::from_millis(900));
        }
        let mut open = self.open;
        let mut retry_login_status = false;
        egui::Window::new("微信读书")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(560.0)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if self.busy {
                        ui.spinner();
                    }
                    if let Some(root) = &self.root {
                        ui.label(format!("数据目录：{}", root.display()));
                    }
                });
                if !self.status.is_empty() {
                    ui.label(&self.status);
                }
                ui.separator();

                if !self.signed_in {
                    ui.label("登录方式一：扫码登录（推荐）");
                    ui.horizontal(|ui| {
                        if ui.button("获取登录二维码").clicked() && !self.busy {
                            self.qr = None;
                            self.send(Task::LoginStart);
                        }
                        if self.qr.is_some() && ui.button("刷新二维码").clicked() && !self.busy {
                            self.qr = None;
                            self.send(Task::LoginStart);
                        }
                    });
                    if let Some(qr) = &self.qr {
                        ui.vertical_centered(|ui| {
                            draw_qr(ui, &qr.url, 220.0);
                            ui.label(format!("二维码有效期约 {} 秒", qr.expires_in_sec));
                            ui.label("手机微信扫一扫，并在手机上确认登录");
                        });
                    }
                    ui.add_space(8.0);
                    ui.label("登录方式二：粘贴网页版 Cookie");
                    ui.add(
                        egui::TextEdit::multiline(&mut self.cookie_input)
                            .desired_rows(3)
                            .desired_width(f32::INFINITY)
                            .hint_text("例如：wr_skey=...; wr_vid=..."),
                    );
                    ui.horizontal(|ui| {
                        if ui.button("导入 Cookie 登录").clicked() && !self.busy {
                            let raw = self.cookie_input.trim().to_string();
                            if raw.is_empty() {
                                self.status = "请先粘贴 Cookie".to_string();
                            } else if let Some(root) = self.root.clone() {
                                match WereadClient::new(&root).and_then(|mut c| c.import_cookie(&raw)) {
                                    Ok(()) => {
                                        self.cookie_input.clear();
                                        self.status = "Cookie 已保存，正在检查登录状态…".to_string();
                                        retry_login_status = true;
                                    }
                                    Err(error) => self.status = format!("Cookie 格式无效：{error}"),
                                }
                            }
                        }
                        if ui.button("刷新登录状态").clicked() && !self.busy {
                            self.send(Task::Status);
                        }
                    });
                    return;
                }

                ui.horizontal(|ui| {
                    ui.label(format!("当前账号：{}", if self.account.is_empty() { "已登录" } else { &self.account }));
                    if ui.button("刷新书架").clicked() && !self.busy {
                        self.send(Task::Shelf);
                    }
                    if ui.button("退出登录").clicked() && !self.busy {
                        self.send(Task::Logout);
                    }
                });
                ui.horizontal(|ui| {
                    let _ = ui.selectable_value(&mut self.tab, Tab::Shelf, "微信书架");
                    let _ = ui.selectable_value(&mut self.tab, Tab::Search, "搜索书籍");
                });
                match self.tab {
                    Tab::Shelf => self.show_shelf_tab(ui),
                    Tab::Search => self.show_search_tab(ui),
                }
            });
        if retry_login_status {
            self.send(Task::Status);
        }
        self.open = open;
    }

    fn show_shelf_tab(&mut self, ui: &mut egui::Ui) {
        if self.shelf.is_empty() {
            ui.label("书架为空，或尚未同步完成。");
            return;
        }
        let books = self.shelf.clone();
        egui::ScrollArea::vertical()
            .max_height(420.0)
            .show(ui, |ui| {
                for book in &books {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.strong(&book.title);
                            let author = if book.author.trim().is_empty() {
                                "未知作者".to_string()
                            } else {
                                book.author.clone()
                            };
                            ui.small(format!("{author} · 阅读进度 {}%", book.read_progress));
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let is_downloading = self.downloading.as_deref() == Some(book.book_id.as_str());
                            let label = if is_downloading { "正在下载…" } else { "下载并导入" };
                            if ui.add_enabled(!self.busy || is_downloading, egui::Button::new(label)).clicked() {
                                self.downloading = Some(book.book_id.clone());
                                self.status = format!("正在下载《{}》，章节较多时需要几分钟…", book.title);
                                self.send(Task::Download(book.book_id.clone()));
                            }
                        });
                    });
                    ui.separator();
                }
            });
    }

    fn show_search_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.search_query)
                    .hint_text("输入书名或作者")
                    .desired_width(320.0),
            );
            if ui.button("搜索").clicked() && !self.busy {
                let query = self.search_query.trim().to_string();
                if query.is_empty() {
                    self.status = "请输入搜索关键词".to_string();
                } else {
                    self.send(Task::Search(query));
                }
            }
        });
        let books = self.search.clone();
        egui::ScrollArea::vertical()
            .max_height(400.0)
            .show(ui, |ui| {
                for book in &books {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.strong(&book.title);
                            let author = if book.author.trim().is_empty() {
                                "未知作者".to_string()
                            } else {
                                book.author.clone()
                            };
                            ui.small(format!("{author} · {}", book.book_id));
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let is_downloading = self.downloading.as_deref() == Some(book.book_id.as_str());
                            let label = if is_downloading { "正在下载…" } else { "下载并导入" };
                            if ui.add_enabled(!self.busy || is_downloading, egui::Button::new(label)).clicked() {
                                self.downloading = Some(book.book_id.clone());
                                self.status = format!("正在下载《{}》，章节较多时需要几分钟…", book.title);
                                self.send(Task::Download(book.book_id.clone()));
                            }
                        });
                    });
                    ui.separator();
                }
            });
    }
}

fn draw_qr(ui: &mut egui::Ui, text: &str, size: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, egui::Color32::WHITE);
    let Ok(code) = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Low) else {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "二维码生成失败",
            egui::FontId::proportional(16.0),
            egui::Color32::BLACK,
        );
        return;
    };
    let modules = code.size();
    let quiet = 4;
    let total = modules + quiet * 2;
    let cell = size / total as f32;
    for y in 0..total {
        for x in 0..total {
            let mx = x as i32 - quiet;
            let my = y as i32 - quiet;
            if mx < 0 || my < 0 || mx >= modules || my >= modules {
                continue;
            }
            if code.get_module(mx, my) {
                let min = egui::pos2(
                    rect.left() + x as f32 * cell,
                    rect.top() + y as f32 * cell,
                );
                let cell_rect = egui::Rect::from_min_size(min, egui::vec2(cell + 0.5, cell + 0.5));
                painter.rect_filled(cell_rect, 0.0, egui::Color32::BLACK);
            }
        }
    }
}

/// 桌面阅读器保存进度时调用：若该书来自微信读书，在后台把进度回传到微信读书。
pub(crate) fn report_reader_progress(
    book_id: &str,
    locator: &rebook_publication::LocatorV1,
) {
    static CLOCK: Mutex<Option<BTreeMap<String, (Instant, i64)>>> = Mutex::new(None);
    let Some(root) = data_root() else {
        return;
    };
    let mapping = load_mapping(&root);
    let Some(entry) = mapping.get(book_id) else {
        return;
    };
    // 仅在已登录时回传，避免无意义的后台请求。
    let state: serde_json::Value = std::fs::read(root.join("state.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(serde_json::Value::Null);
    let cookies = state.get("cookies").and_then(|v| v.as_object());
    let has_login = cookies.is_some_and(|c| {
        c.contains_key("wr_vid") || c.contains_key("wr_skey") || c.contains_key("wr_name")
    });
    if !has_login {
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
            let h = quote.highlight.trim();
            let h: String = h.chars().take(40).collect();
            format!("“{h}”")
        })
        .unwrap_or_default();
    let progress = locator
        .total_progression
        .or(locator.progression)
        .unwrap_or(0.0)
        .clamp(0.0, 1.0)
        * 100.0;
    let chapter_idx = (stem + 1) as i64;
    let clock_key = format!("{book_id}:{chapter_uid}");
    if let Ok(mut guard) = CLOCK.lock() {
        let map = guard.get_or_insert_with(BTreeMap::new);
        if let Some((last, last_offset)) = map.get(&clock_key)
            && last.elapsed() < Duration::from_secs(3)
            && (*last_offset - offset).abs() < 40
        {
            return;
        }
        map.insert(clock_key, (Instant::now(), offset));
    }
    let weread_book_id = entry.book_id.clone();
    let position = ReadPosition {
        chapter_uid,
        chapter_idx,
        offset,
        summary,
        progress,
    };
    std::thread::spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        runtime.block_on(async move {
            match WereadClient::new(&root) {
                Ok(mut client) => {
                    if let Err(error) = client
                        .upload_progress(&weread_book_id, &position, 0)
                        .await
                    {
                        tracing::debug!(%error, "weread progress upload skipped");
                    }
                }
                Err(error) => tracing::debug!(%error, "weread client unavailable"),
            }
        });
    });
}
