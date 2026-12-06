//! Bağlantı başına oturum: kimlik doğrulama, mesaj döngüsü, temizlik.
//!
//! Protokol v2: her mesaj tek satır (`\n` ile biter). İstemci ilk satırda
//! `{"username":..., "password":...}` gönderir; başarılı doğrulamada sunucu
//! `auth_ok` döner. Ek olarak `{"type":"register",...}` kabul edilir
//! (mevcut istemci bunu göndermez, ileride kayıt ekranı için hazır).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::timeout;

use crate::auth::Accounts;
use crate::json_stream::{JsonStream, StreamError, MAX_LINE_BYTES};
use crate::state::{hash_room_password, now_ts, App, ConnId, State};

/// Okuma zaman aşımı (saniye). `KENUCORD_READ_TIMEOUT_SECS` ile ayarlanır.
fn read_timeout_secs() -> u64 {
    std::env::var("KENUCORD_READ_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&v| v > 0)
        .unwrap_or(30)
}

/// Giriş denemesi sınırı.
const MAX_LOGIN_ATTEMPTS: u32 = 5;
const LOGIN_COOLDOWN_SECS: u64 = 300;

static LOGIN_GUARD: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, (u32, Instant)>>> =
    std::sync::OnceLock::new();

fn login_guard() -> &'static std::sync::Mutex<std::collections::HashMap<String, (u32, Instant)>> {
    LOGIN_GUARD.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn login_allowed(username: &str) -> bool {
    let key = username.to_ascii_lowercase();
    let guard = login_guard().lock().unwrap();
    if let Some((count, since)) = guard.get(&key) {
        if *count >= MAX_LOGIN_ATTEMPTS && since.elapsed() < Duration::from_secs(LOGIN_COOLDOWN_SECS) {
            return false;
        }
    }
    true
}

fn record_login_failure(username: &str) {
    let key = username.to_ascii_lowercase();
    let mut guard = login_guard().lock().unwrap();
    let entry = guard.entry(key).or_insert((0, Instant::now()));
    entry.0 += 1;
    entry.1 = Instant::now();
}

fn record_login_success(username: &str) {
    let key = username.to_ascii_lowercase();
    let mut guard = login_guard().lock().unwrap();
    guard.remove(&key);
}
use crate::store::Store;

/// Sunucu davranış ayarları (ortam değişkenlerinden okunur).
#[derive(Clone, Copy)]
pub struct ServerConfig {
    /// Protokoldeki `register` mesajı. Varsayılan **kapalı**: istemcide kayıt
    /// ekranı yok ve uç nokta, kimlik doğrulaması olmadan hesap açılmasına izin
    /// verirdi. `KENUCORD_ALLOW_REGISTER=1` ile açılır; normalde hesaplar
    /// `kenucord-server add-user` ile açılır.
    pub allow_register: bool,
}

impl ServerConfig {
    pub fn from_env() -> Self {
        let allow_register = std::env::var("KENUCORD_ALLOW_REGISTER")
            .map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes"
                )
            })
            .unwrap_or(false);
        Self { allow_register }
    }
}

pub async fn handle<S>(
    socket: S,
    peer: SocketAddr,
    state: State,
    accounts: Arc<Accounts>,
    store: Arc<Store>,
    config: ServerConfig,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(socket);
    let (tx, mut rx) = mpsc::channel::<String>(256);

    let writer_task = tokio::spawn(async move {
        while let Some(payload) = rx.recv().await {
            if writer.write_all(payload.as_bytes()).await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });

    // Ping görevi: yarı açık bağlantıları tespit etmek için periyodik ping.
    let ping_tx = tx.clone();
    let ping_task = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(15)).await;
            let ping = json!({"type": "ping"}).to_string() + "\n";
            if ping_tx.send(ping).await.is_err() {
                break;
            }
        }
    });

    let mut stream = JsonStream::new();
    let mut chunk = [0u8; 4096];

    // ---- el sıkışma: giriş veya kayıt -------------------------------------------
    let username = 'handshake: loop {
        let values = match stream.take_values() {
            Ok(values) => values,
            Err(_) => {
                ping_task.abort();
                drop(tx);
                let _ = writer_task.await;
                return;
            }
        };

        for value in values {
            let username = value
                .get("username")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let password = value
                .get("password")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();

            if value.get("type").and_then(Value::as_str) == Some("register") {
                let payload = if !config.allow_register {
                    json!({
                        "type": "register_error",
                        "msg": "Kayıt bu sunucuda kapalı."
                    })
                } else {
                    match accounts.create(&username, &password).await {
                        Ok(()) => json!({"type": "register_ok", "username": username}),
                        Err(err) => json!({"type": "register_error", "msg": err.to_string()}),
                    }
                };
                let _ = tx.try_send(line(payload));
                continue;
            }

            if !login_allowed(&username) {
                eprintln!("[!] Giriş denemesi sınırı aşıldı: {username} ({peer})");
                let _ = tx.try_send(line(
                    json!({"type": "auth_error", "msg": "Çok fazla başarısız giriş denemesi. Lütfen daha sonra tekrar deneyin."}),
                ));
                ping_task.abort();
                drop(tx);
                let _ = writer_task.await;
                return;
            }

            if !accounts.verify(&username, &password).await {
                record_login_failure(&username);
                eprintln!("[!] Başarısız giriş denemesi: {username} ({peer})");
                let _ = tx.try_send(line(
                    json!({"type": "auth_error", "msg": "Kullanıcı adı veya şifre hatalı!"}),
                ));
                ping_task.abort();
                drop(tx);
                let _ = writer_task.await;
                return;
            }

            // Aktif kullanıcı adı benzersizliği: aynı isimle ikinci oturum reddedilir.
            {
                let app = state.lock().await;
                if app.is_username_active(&username) {
                    drop(app);
                    let _ = tx.try_send(line(
                        json!({"type": "auth_error", "msg": "Bu kullanıcı zaten bağlı."}),
                    ));
                    ping_task.abort();
                    drop(tx);
                    let _ = writer_task.await;
                    return;
                }
            }

            record_login_success(&username);

            // Giriş başarısı metin eşleşmesiyle değil, açık bir onayla bildirilir.
            let _ = tx.try_send(line(json!({"type": "auth_ok", "username": username})));
            break 'handshake username;
        }

        match timeout(Duration::from_secs(read_timeout_secs()), reader.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => stream.push(&chunk[..n]),
            _ => {
                drop(tx);
                ping_task.abort();
                let _ = writer_task.await;
                return;
            }
        }
    };

    println!("[+] Kullanıcı bağlandı: {username} ({peer})");

    // Kalıcı kullanıcı durumu: okunmamışlar ve bildirimler yeniden bağlanmada geri gelir.
    let unread = store.unread(&username).await;
    let notifications = store
        .notifications(&username)
        .await
        .into_iter()
        .filter_map(|payload| serde_json::from_str::<Value>(&payload).ok())
        .collect();

    let conn = {
        let mut app = state.lock().await;
        let conn = app.register(username.clone(), tx.clone());
        app.set_unread(conn, unread);
        app.set_notifications(conn, notifications);
        conn
    };

    {
        let app = state.lock().await;
        app.broadcast_system("lobby", format!("{username} sohbete katıldı."));
        app.send_user_list("lobby");
        app.send_to(
            conn,
            &json!({
                "type": "notification_history",
                "notifications": app.notifications_snapshot(conn),
            }),
        );
        app.send_to(
            conn,
            &json!({"type": "unread_messages", "unread": app.unread_snapshot(conn)}),
        );
        // Son adımlar: kayıtlı avatarlar ve odanın son mesajları.
        app.send_to(conn, &app.avatar_list_payload());
        app.send_to(conn, &app.history_payload("lobby"));
    }

    // ---- mesaj döngüsü ---------------------------------------------------------
    let mut rate_window = Instant::now();
    let mut rate_count: u32 = 0;
    const RATE_LIMIT: u32 = 30;
    'session: loop {
        match stream.take_values() {
            Ok(values) => {
                for value in values {
                    rate_count += 1;
                    if rate_window.elapsed() >= Duration::from_secs(1) {
                        rate_window = Instant::now();
                        rate_count = 1;
                    } else if rate_count > RATE_LIMIT {
                        let _ = tx.try_send(line(json!({
                            "type": "error",
                            "msg": "Çok hızlı mesaj gönderiyorsunuz."
                        })));
                        break 'session;
                    }
                    handle_value(&state, &accounts, &store, conn, &username, value).await;
                    flush_notifications(&state, &store).await;
                }
            }
            Err(err) => {
                let msg = match err {
                    StreamError::TooLarge => {
                        format!("Mesaj çok büyük (üst sınır {MAX_LINE_BYTES} bayt).")
                    }
                    StreamError::Malformed => "Geçersiz mesaj formatı.".to_string(),
                };
                eprintln!("[!] {username}: {msg}");
                let _ = tx.try_send(line(json!({"type": "error", "msg": msg})));
                break 'session;
            }
        }

        match timeout(Duration::from_secs(read_timeout_secs()), reader.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => stream.push(&chunk[..n]),
            _ => break 'session,
        }
    }

    ping_task.abort();

    // ---- temizlik --------------------------------------------------------------
    let leaving = {
        let mut app = state.lock().await;
        app.unregister(conn)
    };

    if let Some((username, room)) = leaving {
        let app = state.lock().await;
        // Eski sunucudaki gibi alan eklenmez: istemci bunu "içinde ':' yok" diye
        // sistem mesajı sayar ve bildirim tetiklemez.
        app.broadcast(
            &room,
            &json!({"type": "message", "msg": format!("{username} bağlantıyı kesti.")}),
            None,
        );
        app.send_user_list(&room);
        println!("[-] Bağlantı kapandı: {username}");
    }

    drop(tx);
    let _ = writer_task.await;
}

/// Biriken bildirim yazmalarını SQLite'a boşaltır. Kilit altında disk I/O yok.
async fn flush_notifications(state: &State, store: &Store) {
    let pending = {
        let mut app = state.lock().await;
        app.take_notification_writes()
    };
    for (username, payload) in pending {
        store.add_notification(&username, &payload).await;
    }
}

/// Protokol v2: her mesaj tek satır, sonunda `\n`.
fn line(value: Value) -> String {
    let mut text = value.to_string();
    text.push('\n');
    text
}

/// Avatar verisi data URL olarak saklanır; tek mesaj 64 KiB sınırının altında kalmalı.
pub const MAX_AVATAR_BYTES: usize = 60 * 1024;

/// Avatar değişimini herkese duyurur ve diğer istemcilere bildirim gönderir.
/// `avatar` `None` ise yalnızca önbellek tazeleme ipucu yayınlanır.
fn publish_profile_update(app: &mut App, conn: ConnId, username: &str, avatar: Option<&str>) {
    let mut payload = json!({
        "type": "profile_picture_update",
        "username": username,
        "timestamp": now_ts(),
    });
    if let Some(avatar) = avatar {
        payload["avatar"] = json!(avatar);
    }
    app.broadcast_all(&payload, None);
    for target in app.all_conns_except(conn) {
        app.notify(
            target,
            "profile_update",
            &format!("{username} profil fotoğrafını güncelledi"),
            Some(username),
            None,
        );
    }
}

async fn handle_value(
    state: &State,
    accounts: &Accounts,
    store: &Store,
    conn: ConnId,
    username: &str,
    value: Value,
) {
    let message_type = value.get("type").and_then(Value::as_str).unwrap_or("");
    let text_field = |key: &str| -> String {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };

    match message_type {
        "message" => {
            let text = text_field("msg");
            let room = {
                let app = state.lock().await;
                app.room_of(conn)
            };
            let timestamp = now_ts();

            // Önce diske yaz, sonra yayınla.
            store
                .add_message(&room, username, &text, timestamp as i64)
                .await;

            let mut app = state.lock().await;
            app.push_history(
                &room,
                json!({
                    "sender": username,
                    "content": text.clone(),
                    "timestamp": timestamp,
                }),
            );
            app.broadcast(
                &room,
                &json!({
                    "type": "message",
                    "msg": format!("{username}: {text}"),
                    "sender": username,
                    "room": room.clone(),
                    "timestamp": timestamp,
                    "message_content": text.clone(),
                    "is_system_message": false,
                }),
                None,
            );

            let mentions: Vec<&str> = text
                .split_whitespace()
                .filter(|word| word.starts_with('@') && word.len() > 1)
                .map(|word| &word[1..])
                .collect();

            if !mentions.is_empty() {
                let targets = app.conns_named(&mentions, conn, username);
                for target in targets {
                    app.notify(
                        target,
                        "mention",
                        &format!("{username} senden bahsetti: {text}"),
                        Some(username),
                        Some(&room),
                    );
                }
            }

            let changed = app.increment_unread(&room, Some(conn), username);
            drop(app);
            for (_, target, target_room, count) in &changed {
                store.save_unread(target, target_room, *count).await;
            }
            // Bildirim, kalıcılık tamamlandıktan sonra gönderilir.
            if !changed.is_empty() {
                let mut app = state.lock().await;
                for (target_conn, _, _, _) in &changed {
                    app.notify(
                        *target_conn,
                        "unread_message",
                        &format!("Yeni mesaj: {room} odasında"),
                        Some(username),
                        Some(&room),
                    );
                }
            }
        }

        "switch_room" => {
            let target = text_field("room");
            let password = text_field("password");
            let mut moved = false;

            {
                let mut app = state.lock().await;

                if !app.has_room(&target) {
                    app.send_to(conn, &json!({"type": "error", "msg": "Oda bulunamadı."}));
                } else if !app.password_ok(&target, &password) {
                    app.send_to(
                        conn,
                        &json!({"type": "room_password_error", "msg": "Şifre hatalı!"}),
                    );
                } else {
                    let old_room = app.room_of(conn);
                    app.move_user(conn, &old_room, &target);
                    moved = true;

                    if app.reset_unread(&target, conn) {
                        let unread = app.unread_snapshot(conn);
                        app.send_to(
                            conn,
                            &json!({"type": "unread_messages", "unread": unread}),
                        );
                    }

                    app.broadcast_system(&old_room, format!("{username} odadan ayrıldı."));
                    app.broadcast_system(&target, format!("{username} odaya katıldı."));

                    app.send_user_list(&old_room);
                    app.send_user_list(&target);
                    // Odaya giren son mesajları görsün.
                    app.send_to(conn, &app.history_payload(&target));

                    app.notify(
                        conn,
                        "room_switch",
                        &format!("{target} odasına geçiş yaptınız"),
                        None,
                        Some(target.as_str()),
                    );
                }
            }

            if moved {
                store.save_unread(username, &target, 0).await;
            }
        }

        "create_room" => {
            let name = text_field("room");
            let kind = {
                let kind = text_field("room_type");
                if kind.is_empty() {
                    "public".to_string()
                } else {
                    kind
                }
            };
            let password = value
                .get("password")
                .and_then(Value::as_str)
                .map(str::to_string);
            // Oda şifresi düz metin olarak tutulmaz; argon2 hash'i saklanır.
            let password_hash = password
                .as_ref()
                .filter(|p| !p.is_empty())
                .map(|p| hash_room_password(p).unwrap_or_else(|| p.clone()));

            let mut created = false;
            {
                let mut app = state.lock().await;
                if app.has_room(&name) {
                    app.send_to(conn, &json!({"type": "error", "msg": "Oda zaten var."}));
                } else {
                    app.add_room(&name, &kind, password_hash.clone());
                    created = true;
                    app.send_to(conn, &json!({"type": "room_created", "room": name.clone()}));

                    let payload = app.room_list_payload();
                    app.broadcast_all(&payload, None);

                    for target in app.all_conns_except(conn) {
                        app.notify(
                            target,
                            "new_room",
                            &format!("{username} yeni bir oda oluşturdu: {name}"),
                            Some(username),
                            Some(name.as_str()),
                        );
                    }
                }
            }

            if created {
                store.add_room(&name, &kind, password_hash).await;
            }
        }

        "get_rooms" => {
            let app = state.lock().await;
            let payload = app.room_list_payload();
            app.send_to(conn, &payload);
        }

        "typing_status" => {
            let is_typing = value
                .get("is_typing")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let app = state.lock().await;
            let room = app.room_of(conn);
            app.broadcast(
                &room,
                &json!({
                    "type": "typing_status",
                    "username": username,
                    "room": room.clone(),
                    "is_typing": is_typing,
                }),
                Some(conn),
            );
        }

        "mark_as_read" => {
            let room = text_field("room");
            {
                let mut app = state.lock().await;
                if app.reset_unread(&room, conn) {
                    let unread = app.unread_snapshot(conn);
                    app.send_to(conn, &json!({"type": "unread_messages", "unread": unread}));
                }
            }
            store.save_unread(username, &room, 0).await;
        }

        "clear_notifications" => {
            {
                let mut app = state.lock().await;
                app.clear_notifications(conn);
                app.send_to(conn, &json!({"type": "notifications_cleared"}));
            }
            store.clear_notifications(username).await;
        }

        // Yeni istemci: avatarı sunucuya yükler ve data URL olarak gönderir.
        // Kalıcı olarak SQLite'a yazılır, ardından herkese yayınlanır.
        "set_avatar" => {
            let avatar = text_field("avatar");
            let valid = avatar.starts_with("data:image/")
                && avatar.contains(";base64,")
                && avatar.len() <= MAX_AVATAR_BYTES;
            if !valid {
                eprintln!("[!] {username}: geçersiz avatar verisi ({} bayt)", avatar.len());
                let app = state.lock().await;
                app.send_to(
                    conn,
                    &json!({"type": "avatar_error", "msg": "Avatar verisi geçersiz veya çok büyük."}),
                );
                return;
            }

            if let Err(err) = accounts.set_avatar(username, &avatar).await {
                eprintln!("[!] Avatar kaydedilemedi ({username}): {err}");
                let app = state.lock().await;
                app.send_to(
                    conn,
                    &json!({"type": "avatar_error", "msg": "Avatar kaydedilemedi."}),
                );
                return;
            }

            let mut app = state.lock().await;
            app.set_avatar(username, avatar.clone());
            publish_profile_update(&mut app, conn, username, Some(&avatar));
        }

        // Eski istemcilerden gelebilir: yalnızca önbellek tazeleme ipucu, veri yok.
        "profile_picture_update" => {
            let mut app = state.lock().await;
            publish_profile_update(&mut app, conn, username, None);
        }

        // Ping/pong: bağlantı canlılık denetimi.
        "ping" => {
            let app = state.lock().await;
            app.send_to(conn, &json!({"type": "pong"}));
        }
        "pong" => {}

        // Eski sunucu bilinmeyen tipte bağlantıyı düşürüyordu; burada yok sayılır.
        _ => {}
    }
}
