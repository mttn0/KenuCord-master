//! KenuCord TCP sunucusu.
//!
//! Kullanım:
//!   kenucord-server                     # sunucuyu başlatır
//!   kenucord-server add-user <isim>     # hesap oluşturur (şifre stdin'den okunur)
//!
//! Ortam değişkenleri:
//!   KENUCORD_ADDR            bağlanılacak arayüz (varsayılan `0.0.0.0`)
//!   KENUCORD_PORT            port (varsayılan `3169`)
//!   KENUCORD_DB              SQLite dosyası (varsayılan `kenucord.db`)
//!   KENUCORD_ALLOW_REGISTER  `1` -> protokoldeki `register` mesajı açılır (varsayılan kapalı)

use std::fs::File;
use std::io::{BufReader, Write};
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::Mutex;

use tokio_rustls::TlsAcceptor;

use rustls::ServerConfig as RustlsServerConfig;
use rustls_pemfile::{certs, private_key};

use kenucord_server::auth::Accounts;
use kenucord_server::session::{self, ServerConfig};
use kenucord_server::state::App;
use kenucord_server::store::Store;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let db_path = std::env::var("KENUCORD_DB").unwrap_or_else(|_| "kenucord.db".to_string());

    let accounts = match Accounts::open(&db_path) {
        Ok(accounts) => accounts,
        Err(err) => {
            eprintln!("[!] Veritabanı açılamadı ({db_path}): {err}");
            std::process::exit(1);
        }
    };

    match args.first().map(String::as_str) {
        Some("add-user") => {
            add_user(&accounts, args.get(1));
            return;
        }
        Some(other) => {
            eprintln!("[!] Bilinmeyen komut: {other}");
            eprintln!("Kullanım: kenucord-server [add-user <kullanıcı adı>]");
            std::process::exit(2);
        }
        None => {}
    }

    let addr = std::env::var("KENUCORD_ADDR").unwrap_or_else(|_| "0.0.0.0".to_string());
    let port: u16 = std::env::var("KENUCORD_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(3169);

    let store = match Store::open(&db_path) {
        Ok(store) => Arc::new(store),
        Err(err) => {
            eprintln!("[!] Kalıcı durum açılamadı ({db_path}): {err}");
            std::process::exit(1);
        }
    };

    let state = Arc::new(Mutex::new(App::new()));
    {
        // Avatarlar, odalar ve son mesajlar SQLite'ta kalıcı; açılışta belleğe alınır.
        let avatars = accounts.avatars_blocking();
        let rooms = store
            .rooms_blocking()
            .into_iter()
            .map(|room| (room.name, room.kind, room.password))
            .collect();
        let mut app = state.lock().await;
        app.set_avatars(avatars);
        app.set_rooms(rooms);
        let room_names = app.room_names();
        for room in room_names {
            let history = store.history_blocking(&room, kenucord_server::store::HISTORY_LIMIT);
            let entries = history
                .into_iter()
                .map(|msg| {
                    serde_json::json!({
                        "sender": msg.sender,
                        "content": msg.content,
                        "timestamp": msg.timestamp,
                    })
                })
                .collect();
            app.set_history(&room, entries);
        }
    }
    let accounts = Arc::new(accounts);
    let config = ServerConfig::from_env();

    // TLS isteğe bağlı: KENUCORD_TLS_CERT ve KENUCORD_TLS_KEY ayarlıysa etkin.
    let tls_acceptor = tls_acceptor_from_env();

    let listener = match TcpListener::bind((addr.as_str(), port)).await {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("[!] {addr}:{port} dinlenemedi: {err}");
            std::process::exit(1);
        }
    };

    let register_state = if config.allow_register {
        "açık"
    } else {
        "kapalı (hesap açmak için: add-user)"
    };
    let tls_state = if tls_acceptor.is_some() { "TLS" } else { "düz" };
    println!("[+] Server başlatıldı {addr}:{port} (hesaplar: {db_path}, kayıt: {register_state}, {tls_state})");

    loop {
        match listener.accept().await {
            Ok((socket, peer)) => {
                println!("[>] Bağlantı: {peer}");
                let state = state.clone();
                let accounts = accounts.clone();
                let store = store.clone();
                if let Some(acceptor) = tls_acceptor.clone() {
                    tokio::spawn(async move {
                        match acceptor.accept(socket).await {
                            Ok(tls) => {
                                session::handle(tls, peer, state, accounts, store, config).await;
                            }
                            Err(err) => eprintln!("[!] TLS handshake hatası ({peer}): {err}"),
                        }
                    });
                } else {
                    tokio::spawn(async move {
                        session::handle(socket, peer, state, accounts, store, config).await;
                    });
                }
            }
            Err(err) => eprintln!("[!] accept hatası: {err}"),
        }
    }
}

fn add_user(accounts: &Accounts, username: Option<&String>) {
    let Some(username) = username else {
        eprintln!("Kullanım: kenucord-server add-user <kullanıcı adı>");
        std::process::exit(2);
    };

    eprint!("Şifre (ekranda görünür): ");
    let _ = std::io::stderr().flush();

    let mut password = String::new();
    if std::io::stdin().read_line(&mut password).is_err() {
        eprintln!("[!] Şifre okunamadı");
        std::process::exit(1);
    }

    match accounts.create_blocking(username, password.trim_end_matches(['\r', '\n'])) {
        Ok(()) => println!("[+] Hesap oluşturuldu: {username}"),
        Err(err) => {
            eprintln!("[!] {err}");
            std::process::exit(1);
        }
    }
}

fn tls_acceptor_from_env() -> Option<TlsAcceptor> {
    let cert_path = std::env::var("KENUCORD_TLS_CERT").ok()?;
    let key_path = std::env::var("KENUCORD_TLS_KEY").ok()?;

    let cert_file = File::open(&cert_path).ok()?;
    let key_file = File::open(&key_path).ok()?;

    let cert_chain: Vec<_> = certs(&mut BufReader::new(cert_file))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let key = private_key(&mut BufReader::new(key_file)).ok()??;

    let config = RustlsServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(cert_chain, key)
        .ok()?;
    Some(TlsAcceptor::from(Arc::new(config)))
}
