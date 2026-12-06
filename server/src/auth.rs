//! Hesap deposu: argon2 (Argon2id) hash'leri + SQLite.
//!
//! Faz R2: eski PHP bağımlılığı (`http://localhost/api.php`) tamamen kaldırıldı.
//! Artık sunucu kendi hesaplarını tutar; şifreler yalnızca argon2 PHC string'i
//! olarak diskte durur, hiçbir yerde düz metin yoktur.
//!
//! Her işlem kendi SQLite bağlantısını açar; argon2 doğrulaması CPU yoğun olduğu
//! için `verify`/`create` sürümleri `spawn_blocking` ile ayrı thread'de çalışır.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use rusqlite::{params, Connection, OptionalExtension};

pub const MIN_USERNAME_LEN: usize = 3;
pub const MAX_USERNAME_LEN: usize = 32;
pub const MIN_PASSWORD_LEN: usize = 6;

#[derive(Debug, PartialEq, Eq)]
pub enum AccountError {
    InvalidUsername,
    WeakPassword,
    AlreadyExists,
    Storage(String),
}

impl std::fmt::Display for AccountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidUsername => write!(
                f,
                "Kullanıcı adı {MIN_USERNAME_LEN}-{MAX_USERNAME_LEN} karakter olmalı; harf, rakam, _, . ve - kullanılabilir."
            ),
            Self::WeakPassword => {
                write!(f, "Şifre en az {MIN_PASSWORD_LEN} karakter olmalı.")
            }
            Self::AlreadyExists => write!(f, "Bu kullanıcı adı zaten kayıtlı."),
            Self::Storage(err) => write!(f, "Veritabanı hatası: {err}"),
        }
    }
}

/// Hesap deposu. Kopyalanabilir: her işlem kendi bağlantısını açar.
#[derive(Clone)]
pub struct Accounts {
    path: Arc<PathBuf>,
}

impl Accounts {
    /// Veritabanını (gerekirse) oluşturur ve şemayı hazırlar. Başlangıçta bir kez çağrılır.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, AccountError> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| AccountError::Storage(err.to_string()))?;
            }
        }
        let accounts = Self { path: Arc::new(path) };
        accounts.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS users (
                     username      TEXT PRIMARY KEY,
                     password_hash TEXT NOT NULL,
                     created_at    INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS avatars (
                     username   TEXT PRIMARY KEY,
                     data       TEXT NOT NULL,
                     updated_at INTEGER NOT NULL
                 );",
            )
        })?;
        Ok(accounts)
    }

    pub fn path(&self) -> &Path {
        self.path.as_path()
    }

    fn with_conn<T>(
        &self,
        run: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> Result<T, AccountError> {
        let conn =
            Connection::open(self.path()).map_err(|err| AccountError::Storage(err.to_string()))?;
        run(&conn).map_err(|err| AccountError::Storage(err.to_string()))
    }

    /// Şifre doğrulaması. CPU yoğun: çağıran taraf bloklayıcı thread'de çalıştırmalı.
    pub fn verify_blocking(&self, username: &str, password: &str) -> bool {
        let stored: Option<String> = match self.with_conn(|conn| {
            conn.query_row(
                "SELECT password_hash FROM users WHERE username = ?1",
                [username],
                |row| row.get(0),
            )
            .optional()
        }) {
            Ok(hash) => hash,
            Err(err) => {
                eprintln!("[!] Hesap okunamadı: {err}");
                return false;
            }
        };

        let Some(stored) = stored else { return false };
        let Ok(parsed) = PasswordHash::new(&stored) else {
            eprintln!("[!] Bozuk şifre hash'i: {username}");
            return false;
        };
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    }

    pub async fn verify(&self, username: &str, password: &str) -> bool {
        let accounts = self.clone();
        let username = username.to_owned();
        let password = password.to_owned();
        tokio::task::spawn_blocking(move || accounts.verify_blocking(&username, &password))
            .await
            .unwrap_or(false)
    }

    /// Hesap oluşturur. CPU yoğun: çağıran taraf bloklayıcı thread'de çalıştırmalı.
    pub fn create_blocking(&self, username: &str, password: &str) -> Result<(), AccountError> {
        let username = username.trim();
        if !valid_username(username) {
            return Err(AccountError::InvalidUsername);
        }
        if password.chars().count() < MIN_PASSWORD_LEN {
            return Err(AccountError::WeakPassword);
        }

        let salt = SaltString::generate(&mut OsRng);
        let hash = Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map_err(|err| AccountError::Storage(err.to_string()))?
            .to_string();

        match self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO users (username, password_hash, created_at) VALUES (?1, ?2, ?3)",
                params![username, hash, now_secs()],
            )
        }) {
            Ok(_) => Ok(()),
            // Yarış koşulunda UNIQUE kısıtı devreye girer.
            Err(AccountError::Storage(err)) if err.contains("UNIQUE") => {
                Err(AccountError::AlreadyExists)
            }
            Err(err) => Err(err),
        }
    }

    pub async fn create(&self, username: &str, password: &str) -> Result<(), AccountError> {
        let accounts = self.clone();
        let username = username.to_owned();
        let password = password.to_owned();
        tokio::task::spawn_blocking(move || accounts.create_blocking(&username, &password))
            .await
            .unwrap_or_else(|err| Err(AccountError::Storage(err.to_string())))
    }

    /// Profil fotoğrafını `data:image/...;base64,...` biçiminde saklar.
    /// Doğrulama (biçim + boyut) çağıran tarafta yapılır.
    pub fn set_avatar_blocking(&self, username: &str, data: &str) -> Result<(), AccountError> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO avatars (username, data, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(username) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at",
                params![username, data, now_secs()],
            )
            .map(|_| ())
        })
    }

    pub async fn set_avatar(&self, username: &str, data: &str) -> Result<(), AccountError> {
        let accounts = self.clone();
        let username = username.to_owned();
        let data = data.to_owned();
        tokio::task::spawn_blocking(move || accounts.set_avatar_blocking(&username, &data))
            .await
            .unwrap_or_else(|err| Err(AccountError::Storage(err.to_string())))
    }

    /// Kayıtlı tüm avatarlar (kullanıcı adı, data URL). SUNUCU AÇILIŞINDA bir kez okunur.
    pub fn avatars_blocking(&self) -> Vec<(String, String)> {
        let result: Result<Vec<(String, String)>, AccountError> = self.with_conn(|conn| {
            let mut stmt = conn.prepare("SELECT username, data FROM avatars")?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect()
        });
        match result {
            Ok(rows) => rows,
            Err(err) => {
                eprintln!("[!] Avatarlar okunamadı: {err}");
                Vec::new()
            }
        }
    }
}

fn valid_username(username: &str) -> bool {
    let len = username.chars().count();
    (MIN_USERNAME_LEN..=MAX_USERNAME_LEN).contains(&len)
        && username
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'))
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_accounts() -> Accounts {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);

        // Testler paralel koşar: her çağrı kendi veritabanını almalı.
        let path = std::env::temp_dir().join(format!(
            "kenucord-auth-test-{}-{}-{}.db",
            std::process::id(),
            now_secs(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&path);
        Accounts::open(&path).unwrap()
    }

    #[test]
    fn kayit_ve_dogrulama() {
        let accounts = temp_accounts();
        accounts.create_blocking("ali", "pw123456").unwrap();
        assert!(accounts.verify_blocking("ali", "pw123456"));
        assert!(!accounts.verify_blocking("ali", "yanlis123"));
        assert!(!accounts.verify_blocking("yok", "pw123456"));
    }

    #[test]
    fn sifre_duz_metin_saklanmaz() {
        let accounts = temp_accounts();
        accounts.create_blocking("ali", "pw123456").unwrap();
        let stored: String = accounts
            .with_conn(|conn| {
                conn.query_row("SELECT password_hash FROM users WHERE username = 'ali'", [], |r| {
                    r.get(0)
                })
            })
            .unwrap();
        assert!(stored.starts_with("$argon2"), "hash: {stored}");
        assert!(!stored.contains("pw123456"));
    }

    #[test]
    fn ayni_isim_ikinci_kez_reddedilir() {
        let accounts = temp_accounts();
        accounts.create_blocking("ali", "pw123456").unwrap();
        assert_eq!(
            accounts.create_blocking("ali", "baska123"),
            Err(AccountError::AlreadyExists)
        );
    }

    #[test]
    fn avatar_kaydedilir_ve_okunur() {
        let accounts = temp_accounts();
        accounts.create_blocking("ali", "pw123456").unwrap();
        accounts
            .set_avatar_blocking("ali", "data:image/png;base64,AAAA")
            .unwrap();
        assert_eq!(
            accounts.avatars_blocking(),
            vec![("ali".to_string(), "data:image/png;base64,AAAA".to_string())]
        );
        // Aynı kullanıcı için ikinci yükleme üzerine yazar.
        accounts
            .set_avatar_blocking("ali", "data:image/jpeg;base64,BBBB")
            .unwrap();
        assert_eq!(accounts.avatars_blocking().len(), 1);
        assert_eq!(accounts.avatars_blocking()[0].1, "data:image/jpeg;base64,BBBB");
    }

    #[test]
    fn zayif_sifre_ve_gecersiz_isim() {
        let accounts = temp_accounts();
        assert_eq!(
            accounts.create_blocking("ali", "123"),
            Err(AccountError::WeakPassword)
        );
        assert_eq!(
            accounts.create_blocking("a b", "pw123456"),
            Err(AccountError::InvalidUsername)
        );
    }
}
