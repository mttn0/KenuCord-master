//! KenuCord sunucusu — `server.py`'nin Rust portu.
//!
//! Tel protokolü mevcut Electron istemcisiyle uyumludur (ayırıcısız JSON,
//! aynı mesaj tipleri), böylece istemci değişmeden bağlanabilir.
//!
//! Faz R1: port. Faz R2: kimlik doğrulama artık PHP'ye değil, bu crate'in
//! içindeki argon2 + SQLite hesap deposuna dayanır.
//!
//! Eski sunucudan farklı olarak ayırıcı yerine akış tabanlı bir JSON tarayıcı
//! kullanılır: bitişik nesneler, `\n` ile ayrılmış nesneler ve içinde `}{`
//! geçen mesajlar da doğru ayrıştırılır.

pub mod auth;
pub mod json_stream;
pub mod session;
pub mod state;
