//! KenuCord sunucusu — `server.py`'nin Rust portu.
//!
//! Tel protokolü v2: her mesaj tek satır (`\n` ile biter), giriş `auth_ok`
//! ile onaylanır, giden her mesajda tekil `id` ve milisaniye `timestamp`
//! bulunur.
//!
//! Faz R1: port. Faz R2: kimlik doğrulama artık PHP'ye değil, bu crate'in
//! içindeki argon2 + SQLite hesap deposuna dayanır. Faz R3 öncesi: istemci
//! avatarları aynı kanaldan alır ve protokol sıkılaştırılmıştır (§13/2).

pub mod auth;
pub mod json_stream;
pub mod session;
pub mod state;
pub mod store;
