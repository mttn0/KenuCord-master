//! Paylaşılan durum: kullanıcılar, odalar, okunmamış sayaçlar, bildirimler.
//!
//! Tüm durum tek bir `tokio::sync::Mutex<App>` arkasında. Yayınlar hedef
//! bağlantıları toplar, sonra gönderir; kilit I/O boyunca tutulmaz. (Eski
//! `server.py`'de kilit olmadığı için `Set changed size during iteration`
//! alınabiliyordu.)

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tokio::sync::mpsc::Sender;
use tokio::sync::Mutex;

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::password_hash::rand_core::OsRng;
use argon2::Argon2;

use crate::store::HISTORY_LIMIT;

pub type ConnId = u64;
pub type State = Arc<Mutex<App>>;

/// JavaScript `Date.now()` ile aynı biçim: milisaniye. İstemci doğrudan
/// `new Date(timestamp)` ile kullanır; saniye karışıklığı kalmaz.
pub fn now_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

pub struct User {
    pub username: String,
    pub room: String,
    pub notifications: Vec<Value>,
    pub unread: HashMap<String, u32>,
    tx: Sender<String>,
}

pub struct Room {
    pub kind: String,
    pub password: Option<String>,
    pub users: HashSet<ConnId>,
}

pub struct App {
    users: HashMap<ConnId, User>,
    rooms: HashMap<String, Room>,
    /// Oda listesi sırası (eski sunucudaki dict ekleme sırasına denk gelir).
    order: Vec<String>,
    next_id: ConnId,
    /// Kalıcı avatarlar: kullanıcı adı -> `data:image/...;base64,...`. Açılışta
    /// SQLite'tan bir kez yüklenir; istemciler bunları ayrı bir HTTP ucu olmadan
    /// aynı TCP bağlantısından alır.
    avatars: HashMap<String, String>,
    /// Giden her mesaja konan tekil `id`. İstemci aynı `id`yi ikinci kez
    /// görürse mesajı atlar (yeniden bağlanmada çift gönderim olmaz).
    next_message_id: Cell<u64>,
    /// Oda başına son mesajlar (istemciye geçmiş olarak gönderilir). Açılışta
    /// SQLite'tan yüklenir, her yeni mesajda güncellenir.
    history: HashMap<String, Vec<Value>>,
    /// Bildirimler RAM'de tutulur; kalıcı yazma için bekleyen kuyruk. Oturum
    /// döngüsü her mesajdan sonra bunu boşaltır (kilit altında disk I/O yok).
    pending_notifications: Vec<(String, String)>,
}

impl App {
    pub fn new() -> Self {
        let mut rooms = HashMap::new();
        rooms.insert(
            "lobby".to_string(),
            Room { kind: "public".to_string(), password: None, users: HashSet::new() },
        );
        Self {
            users: HashMap::new(),
            rooms,
            order: vec!["lobby".to_string()],
            next_id: 1,
            avatars: HashMap::new(),
            next_message_id: Cell::new(1),
            history: HashMap::new(),
            pending_notifications: Vec::new(),
        }
    }

    // ---- bağlantı yaşam döngüsü -------------------------------------------------

    pub fn register(&mut self, username: String, tx: Sender<String>) -> ConnId {
        let id = self.next_id;
        self.next_id += 1;
        self.users.insert(
            id,
            User {
                username,
                room: "lobby".to_string(),
                notifications: Vec::new(),
                unread: HashMap::new(),
                tx,
            },
        );
        if let Some(lobby) = self.rooms.get_mut("lobby") {
            lobby.users.insert(id);
        }
        id
    }

    /// Kullanıcı adı şu an aktif bir bağlantıda kullanılıyor mu?
    pub fn is_username_active(&self, username: &str) -> bool {
        self.users.values().any(|user| user.username == username)
    }

    /// Bağlantıyı düşürür ve (kullanıcı adı, son oda) döndürür.
    pub fn unregister(&mut self, conn: ConnId) -> Option<(String, String)> {
        let user = self.users.remove(&conn)?;
        if let Some(room) = self.rooms.get_mut(&user.room) {
            room.users.remove(&conn);
        }
        Some((user.username, user.room))
    }

    pub fn room_of(&self, conn: ConnId) -> String {
        self.users
            .get(&conn)
            .map(|user| user.room.clone())
            .unwrap_or_else(|| "lobby".to_string())
    }

    // ---- gönderim ---------------------------------------------------------------

    /// Giden mesaja tekil `id` ekler ve satır sonuyla kapatır. Yayınlarda bir
    /// kez çağrılır, böylece odadaki herkes aynı mesaj için aynı `id`yi görür.
    fn encode(&self, data: &Value) -> String {
        let id = self.next_message_id.get();
        self.next_message_id.set(id + 1);
        let mut value = data.clone();
        if let Value::Object(map) = &mut value {
            map.insert("id".to_string(), json!(id));
        }
        let mut line = value.to_string();
        line.push('\n');
        line
    }

    pub fn send_to(&self, conn: ConnId, data: &Value) {
        if let Some(user) = self.users.get(&conn) {
            let _ = user.tx.try_send(self.encode(data));
        }
    }

    pub fn broadcast(&self, room: &str, data: &Value, exclude: Option<ConnId>) {
        let Some(room) = self.rooms.get(room) else { return };
        let payload = self.encode(data);
        for conn in &room.users {
            if Some(*conn) == exclude {
                continue;
            }
            if let Some(user) = self.users.get(conn) {
                let _ = user.tx.try_send(payload.clone());
            }
        }
    }

    pub fn broadcast_all(&self, data: &Value, exclude: Option<ConnId>) {
        let payload = self.encode(data);
        for (conn, user) in &self.users {
            if Some(*conn) == exclude {
                continue;
            }
            let _ = user.tx.try_send(payload.clone());
        }
    }

    /// Katılma/ayrılma gibi sistem mesajları tek biçimde üretilir.
    pub fn broadcast_system(&self, room: &str, text: String) {
        self.broadcast(
            room,
            &json!({
                "type": "message",
                "msg": text,
                "room": room,
                "timestamp": now_ts(),
                "is_system_message": true,
                "sender": "system",
            }),
            None,
        );
    }

    /// Açılışta veritabanından gelen avatarları duruma yükler.
    pub fn set_avatars(&mut self, avatars: Vec<(String, String)>) {
        self.avatars = avatars.into_iter().collect();
    }

    pub fn set_avatar(&mut self, username: &str, data: String) {
        self.avatars.insert(username.to_string(), data);
    }

    /// Açılışta SQLite'tan gelen odaları yükler. `lobby` her zaman vardır ve
    /// listede ilk sırada kalır.
    pub fn set_rooms(&mut self, rooms: Vec<(String, String, Option<String>)>) {
        for (name, kind, password) in rooms {
            if name != "lobby" {
                self.add_room(&name, &kind, password);
            }
        }
    }

    /// Açılışta SQLite'tan gelen geçmişi yükler (oda başına son `HISTORY_LIMIT`).
    pub fn set_history(&mut self, room: &str, messages: Vec<Value>) {
        let mut messages = messages;
        if messages.len() > HISTORY_LIMIT {
            messages.drain(..messages.len() - HISTORY_LIMIT);
        }
        self.history.insert(room.to_string(), messages);
    }

    /// Yeni sohbet mesajını geçmişe ekler (sistem mesajları girmez).
    pub fn push_history(&mut self, room: &str, entry: Value) {
        let entries = self.history.entry(room.to_string()).or_default();
        entries.push(entry);
        while entries.len() > HISTORY_LIMIT {
            entries.remove(0);
        }
    }

    pub fn history_payload(&self, room: &str) -> Value {
        json!({
            "type": "room_history",
            "room": room,
            "messages": self.history.get(room).cloned().unwrap_or_default(),
        })
    }

    /// Bağlantı için kalıcı okunmamış sayaçları yükler.
    pub fn set_unread(&mut self, conn: ConnId, unread: Vec<(String, u32)>) {
        if let Some(user) = self.users.get_mut(&conn) {
            user.unread = unread.into_iter().collect();
        }
    }

    /// Bağlantı için kalıcı bildirimleri yükler.
    pub fn set_notifications(&mut self, conn: ConnId, notifications: Vec<Value>) {
        if let Some(user) = self.users.get_mut(&conn) {
            user.notifications = notifications;
        }
    }

    /// Biriken bildirim yazmalarını alır (oturum döngüsü SQLite'a yazar).
    pub fn take_notification_writes(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.pending_notifications)
    }

    /// Yeni bağlanan istemciye tek mesajda tüm avatarlar.
    pub fn avatar_list_payload(&self) -> Value {
        json!({"type": "avatar_list", "avatars": self.avatars})
    }

    pub fn send_user_list(&self, room: &str) {
        let Some(data) = self.rooms.get(room) else { return };
        let users: Vec<String> = data
            .users
            .iter()
            .filter_map(|conn| self.users.get(conn).map(|user| user.username.clone()))
            .collect();
        self.broadcast(room, &json!({"type": "room_users", "users": users}), None);
    }

    // ---- odalar -----------------------------------------------------------------

    pub fn public_rooms(&self) -> Vec<String> {
        self.order
            .iter()
            .filter(|name| {
                self.rooms
                    .get(*name)
                    .map(|room| room.kind == "public")
                    .unwrap_or(false)
            })
            .cloned()
            .collect()
    }

    pub fn room_list_payload(&self) -> Value {
        json!({"type": "room_list", "rooms": self.public_rooms()})
    }

    /// Tüm odalar (özel odalar dahil), oluşturulma sırasıyla.
    pub fn room_names(&self) -> Vec<String> {
        self.order.clone()
    }

    pub fn has_room(&self, name: &str) -> bool {
        self.rooms.contains_key(name)
    }

    pub fn add_room(&mut self, name: &str, kind: &str, password: Option<String>) {
        if self.rooms.contains_key(name) {
            return;
        }
        self.rooms.insert(
            name.to_string(),
            Room { kind: kind.to_string(), password, users: HashSet::new() },
        );
        self.order.push(name.to_string());
    }

    /// Şifresiz odalar her zaman geçer. Şifreli odalarda saklanan hash
    /// (argon2) doğrulanır; eski düz metin kayıtlar için geriye dönük karşılaştırma.
    pub fn password_ok(&self, name: &str, given: &str) -> bool {
        match self.rooms.get(name).and_then(|room| room.password.as_deref()) {
            Some(expected) => verify_room_password(expected, given),
            None => true,
        }
    }

    pub fn move_user(&mut self, conn: ConnId, from: &str, to: &str) {
        if let Some(room) = self.rooms.get_mut(from) {
            room.users.remove(&conn);
        }
        if let Some(room) = self.rooms.get_mut(to) {
            room.users.insert(conn);
        }
        if let Some(user) = self.users.get_mut(&conn) {
            user.room = to.to_string();
        }
    }

    // ---- okunmamış / bildirimler ------------------------------------------------

    /// Oda anahtarı varsa sayaçları sıfırlar; yanıt yalnızca bu durumda gönderilir.
    pub fn reset_unread(&mut self, room: &str, conn: ConnId) -> bool {
        if let Some(user) = self.users.get_mut(&conn) {
            if let Some(count) = user.unread.get_mut(room) {
                *count = 0;
                return true;
            }
        }
        false
    }

    pub fn unread_snapshot(&self, conn: ConnId) -> Value {
        self.users
            .get(&conn)
            .map(|user| json!(user.unread))
            .unwrap_or_else(|| json!({}))
    }

    pub fn notifications_snapshot(&self, conn: ConnId) -> Value {
        self.users
            .get(&conn)
            .map(|user| json!(user.notifications))
            .unwrap_or_else(|| json!([]))
    }

    pub fn clear_notifications(&mut self, conn: ConnId) {
        if let Some(user) = self.users.get_mut(&conn) {
            user.notifications.clear();
        }
    }

    pub fn conns_named(
        &self,
        names: &[&str],
        exclude_conn: ConnId,
        exclude_name: &str,
    ) -> Vec<ConnId> {
        self.users
            .iter()
            .filter(|(conn, user)| {
                **conn != exclude_conn
                    && user.username != exclude_name
                    && names.contains(&user.username.as_str())
            })
            .map(|(conn, _)| *conn)
            .collect()
    }

    pub fn all_conns_except(&self, conn: ConnId) -> Vec<ConnId> {
        self.users
            .keys()
            .copied()
            .filter(|id| *id != conn)
            .collect()
    }

    /// Bir odadaki mesaj için, o odada olmayan kullanıcılara okunmamış sayacı artırır.
    /// Bildirim gönderilmez; çağıran kaydettikten sonra `notify` ile bildirim
    /// gönderir (kalıcılık istemci bildiriminden önce tamamlansın diye).
    /// Değişen sayaçları (conn, kullanıcı, oda, sayı) döndürür.
    pub fn increment_unread(
        &mut self,
        room: &str,
        exclude: Option<ConnId>,
        sender: &str,
    ) -> Vec<(ConnId, String, String, u32)> {
        let targets: Vec<ConnId> = self
            .users
            .iter()
            .filter(|(conn, user)| {
                Some(**conn) != exclude && user.room != room && user.username != sender
            })
            .map(|(conn, _)| *conn)
            .collect();

        let mut changed = Vec::new();
        for conn in targets {
            let updated = self.users.get_mut(&conn).map(|user| {
                let count = user.unread.entry(room.to_string()).or_insert(0);
                *count += 1;
                (conn, user.username.clone(), room.to_string(), *count)
            });
            if let Some(entry) = updated {
                changed.push(entry);
            }
        }
        changed
    }

    /// Bildirim üretir. Kendi mesajı, kendi odasındaki `unread_message` ve sistem
    /// mesajları için bildirim gönderilmez.
    pub fn notify(
        &mut self,
        conn: ConnId,
        kind: &str,
        content: &str,
        sender: Option<&str>,
        room: Option<&str>,
    ) {
        let Some(user) = self.users.get(&conn) else { return };
        let own_message = sender.map(|name| name == user.username).unwrap_or(false)
            || sender == Some("system");
        let same_room = kind == "unread_message" && room == Some(user.room.as_str());
        if own_message || same_room {
            return;
        }

        let notification = json!({
            "type": "notification",
            "notification_type": kind,
            "content": content,
            "timestamp": now_ts(),
            "sender": sender,
            "room": room,
        });

        // Kalıcı yazma için kuyruğa ekle (oturum döngüsü boşaltır).
        if let Some(user) = self.users.get(&conn) {
            self.pending_notifications
                .push((user.username.clone(), notification.to_string()));
        }

        // Satır sonu + `id` burada eklenir; `get_mut` öncesinde hazırlanır.
        let payload = self.encode(&notification);
        let Some(user) = self.users.get_mut(&conn) else { return };
        user.notifications.push(notification);
        if user.notifications.len() > 50 {
            user.notifications.remove(0);
        }
        let _ = user.tx.try_send(payload);
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

/// Oda şifresini argon2 ile hash'ler. Boş şifre `None` ile temsil edilir
/// (çağıran taraf boş string'i `None`a çevirmelidir).
pub fn hash_room_password(password: &str) -> Option<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .ok()
        .map(|hash| hash.to_string())
}

/// Saklanan (hash veya eski düz metin) şifreyi verilen şifreyle doğrular.
pub fn verify_room_password(expected: &str, given: &str) -> bool {
    if let Ok(parsed) = PasswordHash::new(expected) {
        Argon2::default()
            .verify_password(given.as_bytes(), &parsed)
            .is_ok()
    } else {
        expected == given
    }
}
