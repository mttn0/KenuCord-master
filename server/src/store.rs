//! Kalıcı sunucu durumu: odalar, mesaj geçmişi, okunmamış sayaçlar ve bildirimler.
//!
//! Hesaplarla aynı SQLite dosyasını kullanır; her işlem kendi bağlantısını açar
//! (kısa ömürlü bağlantılar Windows'ta dosya kilidi sorunu çıkarmaz). Sorgular
//! küçük olduğu için senkron sürümler `spawn_blocking` ile sarmalanır.
//!
//! Sınırlar bilinçli: oda başına en fazla 200 mesaj diskte, istemciye son 50
//! mesaj gönderilir, kullanıcı başına 50 bildirim tutulur.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{params, Connection};

/// Bir odaya giren istemciye gönderilen son mesaj sayısı.
pub const HISTORY_LIMIT: usize = 50;
/// Kullanıcı başına saklanan bildirim sayısı.
pub const NOTIFICATION_LIMIT: i64 = 50;
/// Odada diskte tutulan toplam mesaj; daha eskiler silinir.
const ROOM_MESSAGE_CAP: i64 = 200;

#[derive(Clone)]
pub struct Store {
    path: Arc<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRoom {
    pub name: String,
    pub kind: String,
    pub password: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredMessage {
    pub sender: String,
    pub content: String,
    pub timestamp: i64,
}

impl Store {
    /// Veritabanını (gerekirse) oluşturur ve şemayı hazırlar.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, String> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
            }
        }
        let store = Self { path: Arc::new(path) };
        store
            .with_conn(|conn| {
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS rooms (
                         name       TEXT PRIMARY KEY,
                         kind       TEXT NOT NULL,
                         password   TEXT,
                         created_at INTEGER NOT NULL
                     );
                     CREATE TABLE IF NOT EXISTS messages (
                         seq       INTEGER PRIMARY KEY AUTOINCREMENT,
                         room      TEXT NOT NULL,
                         sender    TEXT NOT NULL,
                         content   TEXT NOT NULL,
                         timestamp INTEGER NOT NULL
                     );
                     CREATE INDEX IF NOT EXISTS messages_room_seq ON messages(room, seq);
                     CREATE TABLE IF NOT EXISTS unread (
                         username TEXT NOT NULL,
                         room     TEXT NOT NULL,
                         count    INTEGER NOT NULL,
                         PRIMARY KEY (username, room)
                     );
                     CREATE TABLE IF NOT EXISTS notifications (
                         id       INTEGER PRIMARY KEY AUTOINCREMENT,
                         username TEXT NOT NULL,
                         payload  TEXT NOT NULL
                     );
                     CREATE INDEX IF NOT EXISTS notifications_user ON notifications(username, id);",
                )
            })
            .map_err(|err| err.to_string())?;
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        self.path.as_path()
    }

    fn with_conn<T>(
        &self,
        run: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        let conn = Connection::open(self.path())?;
        run(&conn)
    }

    // ---- odalar ----------------------------------------------------------------

    pub fn rooms_blocking(&self) -> Vec<StoredRoom> {
        let result = self.with_conn(|conn| {
            let mut stmt =
                conn.prepare("SELECT name, kind, password FROM rooms ORDER BY created_at, rowid")?;
            let rows = stmt.query_map([], |row| {
                Ok(StoredRoom {
                    name: row.get(0)?,
                    kind: row.get(1)?,
                    password: row.get(2)?,
                })
            })?;
            rows.collect()
        });
        result.unwrap_or_else(|err| {
            eprintln!("[!] Odalar okunamadı: {err}");
            Vec::new()
        })
    }

    pub fn add_room_blocking(&self, name: &str, kind: &str, password: Option<&str>) {
        let result = self.with_conn(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO rooms (name, kind, password, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![name, kind, password, now_ms()],
            )
            .map(|_| ())
        });
        if let Err(err) = result {
            eprintln!("[!] Oda kaydedilemedi ({name}): {err}");
        }
    }

    // ---- mesajlar --------------------------------------------------------------

    /// Odanın en yeni `limit` mesajı, eskiden yeniye sıralı.
    pub fn history_blocking(&self, room: &str, limit: usize) -> Vec<StoredMessage> {
        let result = self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT sender, content, timestamp FROM (
                     SELECT seq, sender, content, timestamp FROM messages
                     WHERE room = ?1 ORDER BY seq DESC LIMIT ?2
                 ) ORDER BY seq ASC",
            )?;
            let rows = stmt.query_map(params![room, limit as i64], |row| {
                Ok(StoredMessage {
                    sender: row.get(0)?,
                    content: row.get(1)?,
                    timestamp: row.get(2)?,
                })
            })?;
            rows.collect()
        });
        result.unwrap_or_else(|err| {
            eprintln!("[!] Geçmiş okunamadı ({room}): {err}");
            Vec::new()
        })
    }

    pub fn add_message_blocking(
        &self,
        room: &str,
        sender: &str,
        content: &str,
        timestamp: i64,
    ) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO messages (room, sender, content, timestamp) VALUES (?1, ?2, ?3, ?4)",
                params![room, sender, content, timestamp],
            )?;
            conn.execute(
                "DELETE FROM messages WHERE room = ?1 AND seq NOT IN (
                     SELECT seq FROM messages WHERE room = ?1 ORDER BY seq DESC LIMIT ?2
                 )",
                params![room, ROOM_MESSAGE_CAP],
            )?;
            Ok(())
        })
        .map_err(|err| err.to_string())
    }

    // ---- okunmamış -------------------------------------------------------------

    pub fn unread_blocking(&self, username: &str) -> Vec<(String, u32)> {
        let result = self.with_conn(|conn| {
            let mut stmt =
                conn.prepare("SELECT room, count FROM unread WHERE username = ?1")?;
            let rows = stmt.query_map([username], |row| {
                let room: String = row.get(0)?;
                let count: i64 = row.get(1)?;
                Ok((room, count.max(0) as u32))
            })?;
            rows.collect()
        });
        result.unwrap_or_else(|err| {
            eprintln!("[!] Okunmamışlar okunamadı ({username}): {err}");
            Vec::new()
        })
    }

    /// `count == 0` satırı siler; aksi hâlde üzerine yazar.
    pub fn save_unread_blocking(&self, username: &str, room: &str, count: u32) {
        let result = self.with_conn(|conn| {
            if count == 0 {
                conn.execute(
                    "DELETE FROM unread WHERE username = ?1 AND room = ?2",
                    params![username, room],
                )
                .map(|_| ())
            } else {
                conn.execute(
                    "INSERT INTO unread (username, room, count) VALUES (?1, ?2, ?3)
                     ON CONFLICT(username, room) DO UPDATE SET count = excluded.count",
                    params![username, room, count],
                )
                .map(|_| ())
            }
        });
        if let Err(err) = result {
            eprintln!("[!] Okunmamış kaydedilemedi ({username}/{room}): {err}");
        }
    }

    // ---- bildirimler -----------------------------------------------------------

    pub fn notifications_blocking(&self, username: &str) -> Vec<String> {
        let result = self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT payload FROM (
                     SELECT id, payload FROM notifications WHERE username = ?1
                     ORDER BY id DESC LIMIT ?2
                 ) ORDER BY id ASC",
            )?;
            let rows = stmt.query_map(params![username, NOTIFICATION_LIMIT], |row| row.get(0))?;
            rows.collect()
        });
        result.unwrap_or_else(|err| {
            eprintln!("[!] Bildirimler okunamadı ({username}): {err}");
            Vec::new()
        })
    }

    pub fn add_notification_blocking(&self, username: &str, payload: &str) {
        let result = self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO notifications (username, payload) VALUES (?1, ?2)",
                params![username, payload],
            )?;
            conn.execute(
                "DELETE FROM notifications WHERE username = ?1 AND id NOT IN (
                     SELECT id FROM notifications WHERE username = ?1 ORDER BY id DESC LIMIT ?2
                 )",
                params![username, NOTIFICATION_LIMIT],
            )?;
            Ok(())
        });
        if let Err(err) = result {
            eprintln!("[!] Bildirim kaydedilemedi ({username}): {err}");
        }
    }

    pub fn clear_notifications_blocking(&self, username: &str) {
        let result = self.with_conn(|conn| {
            conn.execute("DELETE FROM notifications WHERE username = ?1", [username])
                .map(|_| ())
        });
        if let Err(err) = result {
            eprintln!("[!] Bildirimler silinemedi ({username}): {err}");
        }
    }

    // ---- async sarmalayıcılar (oturumdan çağrılır) ------------------------------

    pub async fn unread(&self, username: &str) -> Vec<(String, u32)> {
        let store = self.clone();
        let username = username.to_owned();
        tokio::task::spawn_blocking(move || store.unread_blocking(&username))
            .await
            .unwrap_or_default()
    }

    pub async fn notifications(&self, username: &str) -> Vec<String> {
        let store = self.clone();
        let username = username.to_owned();
        tokio::task::spawn_blocking(move || store.notifications_blocking(&username))
            .await
            .unwrap_or_default()
    }

    pub async fn add_message(&self, room: &str, sender: &str, content: &str, timestamp: i64) {
        let store = self.clone();
        let (room, sender, content) =
            (room.to_owned(), sender.to_owned(), content.to_owned());
        let result = tokio::task::spawn_blocking(move || {
            store.add_message_blocking(&room, &sender, &content, timestamp)
        })
        .await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(err)) => eprintln!("[!] Mesaj kaydedilemedi: {err}"),
            Err(err) => eprintln!("[!] Mesaj kaydetme görevi düştü: {err}"),
        }
    }

    pub async fn add_room(&self, name: &str, kind: &str, password: Option<String>) {
        let store = self.clone();
        let (name, kind) = (name.to_owned(), kind.to_owned());
        let _ = tokio::task::spawn_blocking(move || {
            store.add_room_blocking(&name, &kind, password.as_deref());
        })
        .await;
    }

    pub async fn save_unread(&self, username: &str, room: &str, count: u32) {
        let store = self.clone();
        let (username, room) = (username.to_owned(), room.to_owned());
        let _ = tokio::task::spawn_blocking(move || {
            store.save_unread_blocking(&username, &room, count);
        })
        .await;
    }

    pub async fn add_notification(&self, username: &str, payload: &str) {
        let store = self.clone();
        let (username, payload) = (username.to_owned(), payload.to_owned());
        let _ = tokio::task::spawn_blocking(move || {
            store.add_notification_blocking(&username, &payload);
        })
        .await;
    }

    pub async fn clear_notifications(&self, username: &str) {
        let store = self.clone();
        let username = username.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            store.clear_notifications_blocking(&username);
        })
        .await;
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> Store {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "kenucord-store-test-{}-{}-{}.db",
            std::process::id(),
            now_ms(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&path);
        Store::open(&path).unwrap()
    }

    #[test]
    fn odalar_ve_mesajlar_kalir() {
        let store = temp_store();
        store.add_room_blocking("gizli", "private", Some("123"));
        store
            .add_message_blocking("lobby", "ali", "merhaba", 1000)
            .unwrap();
        store
            .add_message_blocking("lobby", "veli", "selam", 2000)
            .unwrap();

        let reopened = Store::open(store.path()).unwrap();
        assert_eq!(
            reopened.rooms_blocking(),
            vec![StoredRoom {
                name: "gizli".to_string(),
                kind: "private".to_string(),
                password: Some("123".to_string()),
            }]
        );
        let history = reopened.history_blocking("lobby", 50);
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].content, "merhaba");
        assert_eq!(history[1].sender, "veli");
    }

    #[test]
    fn gecmis_limiti_uygulanir() {
        let store = temp_store();
        for index in 0..10 {
            store
                .add_message_blocking("lobby", "ali", &format!("m{index}"), index)
                .unwrap();
        }
        let history = store.history_blocking("lobby", 3);
        assert_eq!(
            history.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(),
            vec!["m7", "m8", "m9"]
        );
    }

    #[test]
    fn okunmamis_ve_bildirimler_kalir() {
        let store = temp_store();
        store.save_unread_blocking("ali", "lobby", 3);
        store.add_notification_blocking("ali", r#"{"type":"notification","content":"x"}"#);

        let reopened = Store::open(store.path()).unwrap();
        assert_eq!(reopened.unread_blocking("ali"), vec![("lobby".to_string(), 3)]);
        assert_eq!(reopened.notifications_blocking("ali").len(), 1);

        reopened.save_unread_blocking("ali", "lobby", 0);
        reopened.clear_notifications_blocking("ali");
        assert!(reopened.unread_blocking("ali").is_empty());
        assert!(reopened.notifications_blocking("ali").is_empty());
    }
}
