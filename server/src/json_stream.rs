//! Ayırıcısız JSON akışı.
//!
//! Eski istemci (`main.js`) ve eski sunucu (`server.py`) mesajları ayırıcı
//! olmadan arka arkaya gönderiyor: `{"a":1}{"b":2}`. Eski istemci bunu `'}{'`
//! aramasıyla bölmeye çalışıyordu ve içinde `}{` geçen mesajlarda bozuluyordu.
//!
//! Burada süslü parantez/string derinliği sayılarak tam nesneler çıkarılır;
//! araya konan boşluklar ve satır sonları da tolere edilir.

use serde_json::Value;

/// Tek bir protokol mesajı için üst sınır. Eski sunucu `recv(2048)` yüzünden
/// bundan çok daha küçük mesajlarda bile bağlantıyı düşürüyordu. Avatar
/// yüklemesi base64 data URL olarak aynı kanaldan geçtiği için 64 KiB'a
/// çıkarıldı; sınır hâlâ sabit ve sunucu tarafında ayrıca avatar boyutu
/// denetleniyor (`session::MAX_AVATAR_BYTES`).
pub const MAX_VALUE_BYTES: usize = 64 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum StreamError {
    /// Tek bir değer sınırı aştı; akış senkronizasyonu kayboldu.
    TooLarge,
    /// Beklenmeyen bayt (JSON nesnesi/dizisi ile başlamıyor) ya da geçersiz JSON.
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

    /// Tamponda tamamlanmış tüm değerleri sırayla döndürür ve tüketir.
    pub fn take_values(&mut self) -> Result<Vec<Value>, StreamError> {
        let mut out = Vec::new();
        while let Some((value, consumed)) = self.next_value()? {
            out.push(value);
            self.buf.drain(..consumed);
        }
        Ok(out)
    }

    fn next_value(&self) -> Result<Option<(Value, usize)>, StreamError> {
        let mut start = 0;
        while start < self.buf.len() && is_space(self.buf[start]) {
            start += 1;
        }
        if start >= self.buf.len() {
            return Ok(None);
        }
        if self.buf[start] != b'{' && self.buf[start] != b'[' {
            return Err(StreamError::Malformed);
        }

        let mut depth: i32 = 0;
        let mut in_string = false;
        let mut escaped = false;

        for idx in start..self.buf.len() {
            let byte = self.buf[idx];
            if in_string {
                if escaped {
                    escaped = false;
                } else if byte == b'\\' {
                    escaped = true;
                } else if byte == b'"' {
                    in_string = false;
                }
                continue;
            }
            match byte {
                b'"' => in_string = true,
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        let slice = &self.buf[start..=idx];
                        if slice.len() > MAX_VALUE_BYTES {
                            return Err(StreamError::TooLarge);
                        }
                        let value: Value =
                            serde_json::from_slice(slice).map_err(|_| StreamError::Malformed)?;
                        return Ok(Some((value, idx + 1)));
                    }
                }
                _ => {}
            }
        }

        if self.buf.len() - start > MAX_VALUE_BYTES {
            return Err(StreamError::TooLarge);
        }
        Ok(None)
    }
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitisik_nesneleri_ayirir() {
        let mut s = JsonStream::new();
        s.push(br#"{"a":1}{"a":2}"#);
        let values = s.take_values().unwrap();
        assert_eq!(values.len(), 2);
        assert_eq!(values[1]["a"], 2);
    }

    #[test]
    fn string_icindeki_suslu_parantez_bozmaz() {
        let mut s = JsonStream::new();
        s.push(br#"{"msg":"a}{b"}{"msg":"c"}"#);
        let values = s.take_values().unwrap();
        assert_eq!(values.len(), 2);
        assert_eq!(values[0]["msg"], "a}{b");
        assert_eq!(values[1]["msg"], "c");
    }

    #[test]
    fn parcali_gelen_mesaji_bekler() {
        let mut s = JsonStream::new();
        s.push(br#"{"msg":"merha"#);
        assert!(s.take_values().unwrap().is_empty());
        s.push(br#"ba"}"#);
        let values = s.take_values().unwrap();
        assert_eq!(values[0]["msg"], "merhaba");
    }

    #[test]
    fn satir_sonu_tolere_edilir() {
        let mut s = JsonStream::new();
        s.push(b"{\"a\":1}\n{\"a\":2}\n");
        assert_eq!(s.take_values().unwrap().len(), 2);
    }

    #[test]
    fn cok_buyuk_mesaj_reddedilir() {
        let mut s = JsonStream::new();
        s.push(b"{\"msg\":\"");
        s.push(&vec![b'x'; MAX_VALUE_BYTES + 10]);
        assert_eq!(s.take_values(), Err(StreamError::TooLarge));
    }
}
