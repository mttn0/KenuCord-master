//! Uçtan uca testler: gerçek sunucu süreci + gerçek SQLite hesap deposu.
//!
//! Testler `KENUCORD_DB` ile geçici bir veritabanına işaret eder; kimlik
//! doğrulama için kısayol/backdoor yoktur.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use kenucord_server::auth::Accounts;
use kenucord_server::json_stream::MAX_LINE_BYTES;

const PASSWORD: &str = "pw123456";

struct Server {
    child: Child,
    port: u16,
    dir: PathBuf,
    allow_register: bool,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Server {
    /// Süreci kapatıp aynı veritabanıyla yeni bir süreç başlatır (kalıcılık testi).
    fn restart(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        std::thread::sleep(Duration::from_millis(150));
        self.port = free_port();
        self.child = spawn_server(&self.dir, self.port, self.allow_register);
    }
}

fn spawn_server(dir: &Path, port: u16, allow_register: bool) -> Child {
    let db = dir.join("accounts.db");
    let mut command = Command::new(env!("CARGO_BIN_EXE_kenucord-server"));
    command
        .env("KENUCORD_ADDR", "127.0.0.1")
        .env("KENUCORD_PORT", port.to_string())
        .env("KENUCORD_DB", db.to_string_lossy().to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if allow_register {
        command.env("KENUCORD_ALLOW_REGISTER", "1");
    }
    let child = command.spawn().expect("sunucu başlatılamadı");

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        assert!(Instant::now() < deadline, "sunucu zamanında açılmadı");
        std::thread::sleep(Duration::from_millis(50));
    }

    child
}

fn free_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Geçici veritabanı oluşturur, verilen hesapları ekler ve sunucuyu başlatır.
/// Protokoldeki `register` varsayılan olarak kapalıdır.
fn start_with_users(users: &[&str]) -> Server {
    start_with(users, false)
}

fn start_with(users: &[&str], allow_register: bool) -> Server {
    let dir = std::env::temp_dir().join(format!(
        "kenucord-it-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("geçici dizin oluşturulamadı");
    let db = dir.join("accounts.db");

    let accounts = Accounts::open(&db).expect("veritabanı açılamadı");
    for user in users {
        accounts
            .create_blocking(user, PASSWORD)
            .expect("test hesabı oluşturulamadı");
    }

    let port = free_port();
    let child = spawn_server(&dir, port, allow_register);

    Server { child, port, dir, allow_register }
}

struct Client {
    socket: TcpStream,
    buf: Vec<u8>,
}

impl Client {
    fn connect(port: u16) -> Self {
        let socket = TcpStream::connect(("127.0.0.1", port)).expect("bağlanamadı");
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        Self { socket, buf: Vec::new() }
    }

    /// Protokol v2 girişi: tek satır, `\n` ile biter.
    fn login(port: u16, username: &str) -> Self {
        let mut client = Self::connect(port);
        client.send(&format!(
            r#"{{"username":"{username}","password":"{PASSWORD}"}}"#
        ));
        client
    }

    /// Tek bir mesajı satır sonuyla gönderir.
    fn send(&mut self, raw: &str) {
        self.send_raw(&format!("{raw}\n"));
    }

    /// Ham baytlar: çerçeveleme testleri için (satır sonu eklenmez).
    fn send_raw(&mut self, raw: &str) {
        self.socket.write_all(raw.as_bytes()).expect("yazma hatası");
    }

    fn next_opt(&mut self) -> Option<Value> {
        loop {
            if let Some(value) = take_one(&mut self.buf) {
                return Some(value);
            }
            let mut chunk = [0u8; 4096];
            match self.socket.read(&mut chunk) {
                Ok(0) => return take_one(&mut self.buf),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(err) => panic!("okuma hatası: {err}"),
            }
        }
    }

    fn next(&mut self) -> Value {
        self.next_opt().expect("bağlantı beklenmedik şekilde kapandı")
    }

    fn next_of_type(&mut self, wanted: &str) -> Value {
        for _ in 0..50 {
            let value = self.next();
            if value["type"] == wanted {
                return value;
            }
        }
        panic!("{wanted} tipinde mesaj gelmedi");
    }

    fn next_notification(&mut self, wanted: &str) -> Value {
        for _ in 0..50 {
            let value = self.next();
            if value["type"] == "notification" && value["notification_type"] == wanted {
                return value;
            }
        }
        panic!("{wanted} bildirimi gelmedi");
    }

    fn next_message_containing(&mut self, needle: &str) -> Value {
        for _ in 0..50 {
            let value = self.next();
            if value["type"] == "message"
                && value["msg"].as_str().unwrap_or("").contains(needle)
            {
                return value;
            }
        }
        panic!("\"{needle}\" içeren mesaj gelmedi");
    }
}

/// İstemci tarafıyla aynı kural: satır başına bir mesaj. Bu, sunucunun
/// mesajları `\n` olmadan birleştirmesi gibi hataları testte görünür kılar.
fn take_one(buf: &mut Vec<u8>) -> Option<Value> {
    loop {
        let pos = buf.iter().position(|byte| *byte == b'\n')?;
        let mut line: Vec<u8> = buf.drain(..=pos).collect();
        line.pop();
        let line = line
            .iter()
            .copied()
            .skip_while(u8::is_ascii_whitespace)
            .collect::<Vec<u8>>();
        if line.is_empty() {
            continue;
        }
        let value: Value = serde_json::from_slice(&line).expect("geçersiz JSON");
        return Some(value);
    }
}

#[test]
fn giris_dizisi_protokol_v2() {
    let server = start_with_users(&["ali"]);
    let mut client = Client::login(server.port, "ali");

    // Giriş, metin eşleşmesi yerine açık onayla bildirilir.
    let auth = client.next();
    assert_eq!(auth["type"], "auth_ok");
    assert_eq!(auth["username"], "ali");

    let welcome = client.next();
    assert_eq!(welcome["type"], "message");
    assert_eq!(welcome["msg"], "ali sohbete katıldı.");
    assert_eq!(welcome["room"], "lobby");
    assert_eq!(welcome["sender"], "system");
    assert_eq!(welcome["is_system_message"], true);
    assert!(welcome["timestamp"].is_f64(), "timestamp sayı olmalı");
    assert!(
        welcome["timestamp"].as_f64().unwrap() > 1_600_000_000_000.0,
        "timestamp milisaniye olmalı"
    );
    assert!(welcome["id"].is_u64(), "çıkan her mesajda tekil id olmalı");

    let users = client.next();
    assert_eq!(users["type"], "room_users");
    assert_eq!(users["users"], json!(["ali"]));

    let history = client.next();
    assert_eq!(history["type"], "notification_history");
    assert_eq!(history["notifications"], json!([]));

    let unread = client.next();
    assert_eq!(unread["type"], "unread_messages");
    assert_eq!(unread["unread"], json!({}));

    // Avatarlar aynı bağlantıdan gelir; ayrı HTTP/PHP ucu yok.
    let avatars = client.next();
    assert_eq!(avatars["type"], "avatar_list");
    assert_eq!(avatars["avatars"], json!({}));

    // Son olarak odanın kalıcı geçmişi (boş lobby).
    let history = client.next();
    assert_eq!(history["type"], "room_history");
    assert_eq!(history["room"], "lobby");
    assert_eq!(history["messages"], json!([]));
}

#[test]
fn yanlis_sifre_reddedilir_ve_baglanti_kapanir() {
    let server = start_with_users(&["ali"]);

    let mut wrong = Client::connect(server.port);
    wrong.send(r#"{"username":"ali","password":"yanlis123"}"#);
    assert_eq!(wrong.next()["type"], "auth_error");
    assert!(wrong.next_opt().is_none(), "bağlantı kapanmalı");

    // doğru şifre hâlâ çalışıyor
    let mut client = Client::login(server.port, "ali");
    assert_eq!(client.next()["type"], "auth_ok");
    assert_eq!(client.next()["msg"], "ali sohbete katıldı.");
}

#[test]
fn kayit_varsayilan_olarak_kapalidir() {
    let server = start_with_users(&[]);
    let mut client = Client::connect(server.port);

    client.send(&format!(
        r#"{{"type":"register","username":"yeni","password":"{PASSWORD}"}}"#
    ));
    let denied = client.next();
    assert_eq!(denied["type"], "register_error");
    assert!(
        denied["msg"].as_str().unwrap_or("").contains("kapalı"),
        "beklenen mesaj: {denied}"
    );

    // hesap gerçekten oluşmamış olmalı
    client.send(&format!(
        r#"{{"username":"yeni","password":"{PASSWORD}"}}"#
    ));
    assert_eq!(client.next()["type"], "auth_error");
}

#[test]
fn kayit_acildiginda_hesap_olusturur_ve_tekrarini_reddeder() {
    let server = start_with(&[], true);
    let mut client = Client::connect(server.port);

    client.send(&format!(
        r#"{{"type":"register","username":"yeni","password":"{PASSWORD}"}}"#
    ));
    let ok = client.next();
    assert_eq!(ok["type"], "register_ok");
    assert_eq!(ok["username"], "yeni");

    client.send(r#"{"type":"register","username":"yeni","password":"baska123"}"#);
    assert_eq!(client.next()["type"], "register_error");

    client.send(r#"{"type":"register","username":"ab","password":"pw123456"}"#);
    assert_eq!(client.next()["type"], "register_error");

    client.send(r#"{"type":"register","username":"baska","password":"123"}"#);
    assert_eq!(client.next()["type"], "register_error");

    // kayıt sonrası aynı bağlantıdan giriş
    client.send(&format!(
        r#"{{"username":"yeni","password":"{PASSWORD}"}}"#
    ));
    assert_eq!(client.next()["type"], "auth_ok");
    assert_eq!(client.next()["msg"], "yeni sohbete katıldı.");
}

#[test]
fn satir_ayirici_ve_suslu_parantezli_mesajlar_bozulmaz() {
    let server = start_with_users(&["ali"]);
    let mut ali = Client::login(server.port, "ali");
    for _ in 0..7 {
        ali.next();
    }

    // Tek TCP yazımında iki satır: ikisi de ayrı mesaj olur.
    ali.send_raw("{\"type\":\"message\",\"msg\":\"bir\"}\n{\"type\":\"message\",\"msg\":\"iki\"}\n");
    let first = ali.next();
    let second = ali.next();
    assert_eq!(first["msg"], "ali: bir");
    assert_eq!(first["message_content"], "bir");
    assert_eq!(first["is_system_message"], false);
    assert_eq!(second["msg"], "ali: iki");

    // İçinde "}{" geçen mesaj: eski "'}{' ile bölme" mantığını kıran durum.
    ali.send(r#"{"type":"message","msg":"a}{b"}"#);
    let braced = ali.next();
    assert_eq!(braced["msg"], "ali: a}{b");
    assert_eq!(braced["message_content"], "a}{b");

    // Satır sonundaki boşluk/CR tolere edilir.
    ali.send_raw("{\"type\":\"get_rooms\"}\r\n");
    let rooms = ali.next_of_type("room_list");
    assert_eq!(rooms["rooms"], json!(["lobby"]));
}

#[test]
fn ayiricisiz_mesaj_reddedilir_ve_baglanti_kapanir() {
    let server = start_with_users(&["ali"]);
    let mut ali = Client::login(server.port, "ali");
    for _ in 0..7 {
        ali.next();
    }

    // Eski biçim (bitişik nesneler) artık geçersiz: satır yok.
    ali.send_raw("{\"type\":\"message\",\"msg\":\"a\"}{\"type\":\"message\",\"msg\":\"b\"}\n");

    let error = ali.next_of_type("error");
    assert!(
        error["msg"].as_str().unwrap_or("").contains("Geçersiz"),
        "hata mesajı beklenirdi: {error}"
    );
    assert!(ali.next_opt().is_none(), "bağlantı kapanmalı");
}

#[test]
fn odalar_sifreler_bildirimler_ve_typing() {
    let server = start_with_users(&["ali", "veli"]);

    let mut ali = Client::login(server.port, "ali");
    for _ in 0..7 {
        ali.next();
    }

    let mut veli = Client::login(server.port, "veli");
    assert_eq!(veli.next()["type"], "auth_ok");
    let veli_welcome = veli.next();
    assert_eq!(veli_welcome["msg"], "veli sohbete katıldı.");

    // ali de katılma yayınını ve güncel kullanıcı listesini alır
    let ali_welcome = ali.next_message_containing("veli sohbete katıldı.");
    assert_eq!(ali_welcome["room"], "lobby");
    let users2 = ali.next_of_type("room_users");
    assert_eq!(users2["users"].as_array().unwrap().len(), 2);

    // özel oda
    veli.send(r#"{"type":"create_room","room":"gizli","room_type":"private","password":"123"}"#);
    let created = veli.next_of_type("room_created");
    assert_eq!(created["room"], "gizli");
    let room_list = veli.next_of_type("room_list");
    assert_eq!(
        room_list["rooms"],
        json!(["lobby"]),
        "özel oda herkese açık listeye sızmamalı"
    );

    // aynı isimle ikinci oda reddedilir
    veli.send(r#"{"type":"create_room","room":"gizli","room_type":"private","password":"x"}"#);
    assert_eq!(veli.next_of_type("error")["msg"], "Oda zaten var.");

    // olmayan oda
    veli.send(r#"{"type":"switch_room","room":"yok-boyle-oda"}"#);
    assert_eq!(veli.next_of_type("error")["msg"], "Oda bulunamadı.");

    // şifresiz ve yanlış şifreli geçiş reddedilir
    veli.send(r#"{"type":"switch_room","room":"gizli"}"#);
    assert_eq!(veli.next_of_type("room_password_error")["msg"], "Şifre hatalı!");
    veli.send(r#"{"type":"switch_room","room":"gizli","password":"000"}"#);
    assert_eq!(veli.next_of_type("room_password_error")["msg"], "Şifre hatalı!");

    // doğru şifre
    veli.send(r#"{"type":"switch_room","room":"gizli","password":"123"}"#);
    let join = veli.next_message_containing("veli odaya katıldı.");
    assert_eq!(join["room"], "gizli");
    assert_eq!(join["is_system_message"], true);
    let switch_note = veli.next_notification("room_switch");
    assert!(switch_note["content"].as_str().unwrap().contains("gizli"));

    // başka odadayken gelen mesaj: okunmamış + mention
    ali.send(r#"{"type":"message","msg":"@veli selam"}"#);
    let echo = ali.next_message_containing("@veli selam");
    assert_eq!(echo["sender"], "ali");
    let mention = veli.next_notification("mention");
    assert_eq!(mention["sender"], "ali");

    veli.send(r#"{"type":"mark_as_read","room":"lobby"}"#);
    let unread = veli.next_of_type("unread_messages");
    assert_eq!(unread["unread"]["lobby"], 0);

    veli.send(r#"{"type":"clear_notifications"}"#);
    veli.next_of_type("notifications_cleared");

    // yazıyor göstergesi: odadakine gider, kendine yankılanmaz
    veli.send(r#"{"type":"switch_room","room":"lobby"}"#);
    veli.next_message_containing("veli odaya katıldı.");

    ali.send(r#"{"type":"typing_status","is_typing":true}"#);
    let typing = veli.next_of_type("typing_status");
    assert_eq!(typing["username"], "ali");
    assert_eq!(typing["is_typing"], true);
    assert_eq!(typing["room"], "lobby");

    ali.send(r#"{"type":"get_rooms"}"#);
    loop {
        let value = ali.next();
        assert_ne!(
            value["type"], "typing_status",
            "yazıyor durumu gönderene yankılanmamalı"
        );
        if value["type"] == "room_list" {
            break;
        }
    }
}

#[test]
fn cok_buyuk_mesaj_hata_doner_ve_baglanti_kapanir() {
    let server = start_with_users(&["ali", "yeni"]);
    let mut ali = Client::login(server.port, "ali");
    for _ in 0..7 {
        ali.next();
    }

    let payload = format!(
        r#"{{"type":"message","msg":"{}"}}"#,
        "x".repeat(MAX_LINE_BYTES + 1024)
    );
    ali.send(&payload);

    let mut saw_error = false;
    while let Some(value) = ali.next_opt() {
        if value["type"] == "error" {
            saw_error = true;
        }
    }
    assert!(saw_error, "boyut aşımında hata mesajı gelmedi");

    // sunucu ayakta kalmalı: yeni istemci bağlanabiliyor
    let mut yeni = Client::login(server.port, "yeni");
    assert_eq!(yeni.next()["type"], "auth_ok");
    assert_eq!(yeni.next()["msg"], "yeni sohbete katıldı.");
}

#[test]
fn avatar_yuklenir_yayinlanir_ve_yeniden_baglaniyor() {
    let server = start_with_users(&["ali", "veli"]);
    let mut ali = Client::login(server.port, "ali");
    for _ in 0..7 {
        ali.next();
    }

    let mut veli = Client::login(server.port, "veli");
    for _ in 0..7 {
        veli.next();
    }

    let avatar = "data:image/png;base64,AAAA";
    ali.send(&format!(r#"{{"type":"set_avatar","avatar":"{avatar}"}}"#));

    // Gönderen de dahil herkes güncellemeyi alır.
    let update = veli.next_of_type("profile_picture_update");
    assert_eq!(update["username"], "ali");
    assert_eq!(update["avatar"], avatar);

    let own = ali.next_of_type("profile_picture_update");
    assert_eq!(own["avatar"], avatar);

    // Avatar SQLite'ta kalıcı: yeni bağlanan istemci avatar_list ile alır.
    drop(veli);
    std::thread::sleep(std::time::Duration::from_millis(100));
    let mut yeni = Client::login(server.port, "veli");
    let list = yeni.next_of_type("avatar_list");
    assert_eq!(list["avatars"]["ali"], avatar);
}

#[test]
fn gecersiz_avatar_reddedilir() {
    let server = start_with_users(&["ali"]);
    let mut ali = Client::login(server.port, "ali");
    for _ in 0..7 {
        ali.next();
    }

    // data URL olmayan veri kabul edilmez.
    ali.send(r#"{"type":"set_avatar","avatar":"http://localhost/profile/ali.png"}"#);
    let err = ali.next_of_type("avatar_error");
    assert!(err["msg"].as_str().unwrap_or("").contains("geçersiz"));
}

#[test]
fn odalar_mesajlar_ve_okunmamis_yeniden_baslatmada_kalir() {
    let mut server = start_with_users(&["ali", "veli"]);

    let mut ali = Client::login(server.port, "ali");
    for _ in 0..7 {
        ali.next();
    }
    ali.send(r#"{"type":"message","msg":"kalici mesaj"}"#);
    ali.next_message_containing("kalici mesaj");

    ali.send(r#"{"type":"create_room","room":"kalici-oda","room_type":"public"}"#);
    ali.next_of_type("room_created");

    // veli özel odaya geçer; ali lobby'de mesaj atınca veli'de okunmamış birikir.
    let mut veli = Client::login(server.port, "veli");
    for _ in 0..7 {
        veli.next();
    }
    veli.send(r#"{"type":"switch_room","room":"kalici-oda"}"#);
    veli.next_of_type("room_history");

    ali.send(r#"{"type":"message","msg":"lobby icin"}"#);
    veli.next_notification("unread_message");

    // Süreç yeniden başlar: her şey aynı SQLite dosyasından geri gelmeli.
    server.restart();

    let mut ali2 = Client::login(server.port, "ali");
    let history = ali2.next_of_type("room_history");
    assert_eq!(history["room"], "lobby");
    let contents: Vec<String> = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["content"].as_str().unwrap().to_string())
        .collect();
    assert!(contents.contains(&"kalici mesaj".to_string()), "{contents:?}");
    assert!(contents.contains(&"lobby icin".to_string()), "{contents:?}");

    ali2.send(r#"{"type":"get_rooms"}"#);
    let rooms = ali2.next_of_type("room_list");
    assert!(
        rooms["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|room| room == "kalici-oda"),
        "özel oda yeniden başlatmada kayboldu: {rooms}"
    );

    let mut veli2 = Client::login(server.port, "veli");
    let unread = veli2.next_of_type("unread_messages");
    assert_eq!(unread["unread"]["lobby"], 1, "okunmamış kalıcı değil: {unread}");
}
