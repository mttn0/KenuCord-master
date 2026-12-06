//! Satır tabanlı JSON akışı.
//!
//! Protokol v2: her mesaj tek satır, `\n` ile biter. Eski sürüm ayırıcısız
//! bitişik nesneleri (`{"a":1}{"b":2}`) süslü parantez sayarak ayırıyordu;
//! bu, kenar durumlarda (çok büyük mesaj, yarım kalan tampon) kırılgan.
//! Satır sonu hem sunucuda hem istemcide (`main.js`) aynı şekilde uygulanır.
//!
//! JSON içindeki gerçek satır sonları `\n` olarak kaçışlandığı için satır
//! bölme, mesaj içeriğini asla bozmaz.

use serde_json::Value;

/// Tek bir satır (protokol mesajı) için üst sınır. Avatar base64 data URL'i
/// de aynı kanaldan geçtiği için 64 KiB; sunucu ayrıca avatar boyutunu
/// denetler (`session::MAX_AVATAR_BYTES`).
pub const MAX_LINE_BYTES: usize = 64 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum StreamError {
    /// Tek bir satır sınırı aştı; akış senkronizasyonu kayboldu.
    TooLarge,
    /// Satır geçerli JSON değil.
    Malformed,
}

#[derive(Default)]
pub struct JsonStream {
    buf: Vec<u8>,
}

impl JsonStream {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// Tamponda tamamlanmış (`\n` ile bitmiş) tüm satırları sırayla döndürür
    /// ve tüketir. Boş satırlar yok sayılır.
    pub fn take_values(&mut self) -> Result<Vec<Value>, StreamError> {
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            line.pop(); // `\n`
            let line = trim_ascii(&line);
            if line.is_empty() {
                continue;
            }
            if line.len() > MAX_LINE_BYTES {
                return Err(StreamError::TooLarge);
            }
            let value: Value =
                serde_json::from_slice(line).map_err(|_| StreamError::Malformed)?;
            out.push(value);
        }

        // Satır sonu gelmeden sınırı aşan veri: akış artık güvenilir değil.
        if self.buf.len() > MAX_LINE_BYTES {
            return Err(StreamError::TooLarge);
        }
        Ok(out)
    }
}

fn trim_ascii(mut bytes: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = bytes {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let [rest @ .., last] = bytes {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn satir_basina_bir_mesaj() {
        let mut s = JsonStream::new();
        s.push(b"{\"a\":1}\n{\"a\":2}\n");
        let values = s.take_values().unwrap();
        assert_eq!(values.len(), 2);
        assert_eq!(values[1]["a"], 2);
    }

    #[test]
    fn satir_icindeki_suslu_parantez_bozmaz() {
        let mut s = JsonStream::new();
        s.push(b"{\"msg\":\"a}{b\"}\n{\"msg\":\"c\"}\n");
        let values = s.take_values().unwrap();
        assert_eq!(values[0]["msg"], "a}{b");
        assert_eq!(values[1]["msg"], "c");
    }

    #[test]
    fn parcali_gelen_mesaji_bekler() {
        let mut s = JsonStream::new();
        s.push(b"{\"msg\":\"merha");
        assert!(s.take_values().unwrap().is_empty());
        s.push(b"ba\"}\n");
        let values = s.take_values().unwrap();
        assert_eq!(values[0]["msg"], "merhaba");
    }

    #[test]
    fn crlf_ve_bos_satirlar_tolere_edilir() {
        let mut s = JsonStream::new();
        s.push(b"{\"a\":1}\r\n\n{\"a\":2}\n");
        assert_eq!(s.take_values().unwrap().len(), 2);
    }

    #[test]
    fn ayiricisiz_bitisik_nesneler_reddedilir() {
        let mut s = JsonStream::new();
        s.push(b"{\"a\":1}{\"a\":2}\n");
        assert_eq!(s.take_values(), Err(StreamError::Malformed));
    }

    #[test]
    fn cok_buyuk_satir_reddedilir() {
        let mut s = JsonStream::new();
        s.push(b"{\"msg\":\"");
        s.push(&vec![b'x'; MAX_LINE_BYTES + 10]);
        assert_eq!(s.take_values(), Err(StreamError::TooLarge));
    }

    #[test]
    fn satir_sonu_gelmeden_buyuyen_tampon_reddedilir() {
        let mut s = JsonStream::new();
        s.push(&vec![b'x'; MAX_LINE_BYTES + 1]);
        assert_eq!(s.take_values(), Err(StreamError::TooLarge));
    }
}
