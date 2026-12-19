//! 直连客户端加密通道（X25519 + HKDF-SHA256 + AES-256-GCM 分帧）。
//!
//! 用后端静态 X25519 公钥（经 `/v1/mode` 获取，由后端域名的 TLS 证书背书）做临时 ECDH，
//! 每次连接协商出两个方向的 AES-256-GCM 会话密钥。
//! 建立时先发送 32 字节客户端临时公钥，随后双向使用 4 字节大端长度前缀的加密帧传输。

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hkdf::Hkdf;
use rand::rngs::OsRng;
use sha2::Sha256;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use x25519_dalek::{EphemeralSecret, PublicKey};

const HANDSHAKE_INFO: &[u8] = b"kiro-direct-v1 handshake";
const MAX_FRAME: usize = 1 << 20;
const MAX_CHUNK: usize = 65536;
const TAG_LEN: usize = 16;

/// 解析后端经 `/v1/mode` 返回的严格 43 字符 base64url X25519 公钥（32 字节）。
pub fn parse_server_key(value: &str) -> Result<[u8; 32], String> {
    if value.len() != 43
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("Invalid direct key".to_string());
    }
    let raw = URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| "Invalid direct key".to_string())?;
    raw.try_into().map_err(|_| "Invalid direct key".to_string())
}

fn make_nonce(counter: u64) -> Nonce<aes_gcm::aead::consts::U12> {
    let mut buf = [0u8; 12];
    buf[4..12].copy_from_slice(&counter.to_be_bytes());
    *Nonce::from_slice(&buf)
}

fn derive_keys(shared_secret: &[u8; 32]) -> Result<([u8; 32], [u8; 32]), String> {
    let hk = Hkdf::<Sha256>::new(Some(&[]), shared_secret);
    let mut okm = [0u8; 64];
    hk.expand(HANDSHAKE_INFO, &mut okm)
        .map_err(|_| "HKDF expansion failed".to_string())?;
    let mut c2s = [0u8; 32];
    let mut s2c = [0u8; 32];
    c2s.copy_from_slice(&okm[0..32]);
    s2c.copy_from_slice(&okm[32..64]);
    Ok((c2s, s2c))
}

/// 在已完成 101 Switching Protocols 的直连隧道上建立双向加密流。
pub struct DirectChannel<S> {
    inner: S,
    c2s: Aes256Gcm,
    s2c: Aes256Gcm,
    send_counter: u64,
    recv_counter: u64,
    /// 待发送字节（初始包含 32 字节客户端临时公钥，其后为加密帧）。
    write_buf: Vec<u8>,
    write_pos: usize,
    /// 从底层流读取的尚未完整解码的密文缓冲。
    enc_buf: Vec<u8>,
    /// 已解密但尚未被上层读取的明文缓冲。
    plain_buf: Vec<u8>,
    plain_pos: usize,
}

impl<S> DirectChannel<S> {
    /// 生成临时 X25519 密钥对，协商会话密钥，并把 32 字节客户端公钥排队在首帧之前发送。
    pub fn new(inner: S, server_key: [u8; 32]) -> Result<Self, String> {
        let eph_secret = EphemeralSecret::random_from_rng(OsRng);
        let eph_public = PublicKey::from(&eph_secret).to_bytes();
        let shared = eph_secret.diffie_hellman(&PublicKey::from(server_key));
        let (c2s_key, s2c_key) = derive_keys(shared.as_bytes())?;

        let c2s = Aes256Gcm::new_from_slice(&c2s_key)
            .map_err(|_| "Failed to initialize send cipher".to_string())?;
        let s2c = Aes256Gcm::new_from_slice(&s2c_key)
            .map_err(|_| "Failed to initialize recv cipher".to_string())?;

        Ok(Self {
            inner,
            c2s,
            s2c,
            send_counter: 0,
            recv_counter: 0,
            write_buf: eph_public.to_vec(),
            write_pos: 0,
            enc_buf: Vec::new(),
            plain_buf: Vec::new(),
            plain_pos: 0,
        })
    }

    fn flush_write_buf(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>>
    where
        S: AsyncWrite + Unpin,
    {
        while self.write_pos < self.write_buf.len() {
            match Pin::new(&mut self.inner).poll_write(cx, &self.write_buf[self.write_pos..]) {
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "Direct tunnel closed while writing",
                    )));
                }
                Poll::Ready(Ok(n)) => {
                    self.write_pos += n;
                }
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Pending => return Poll::Pending,
            }
        }
        self.write_buf.clear();
        self.write_pos = 0;
        Poll::Ready(Ok(()))
    }

    fn encrypt_and_queue(&mut self, plain: &[u8]) -> io::Result<()> {
        let nonce = make_nonce(self.send_counter);
        self.send_counter = self
            .send_counter
            .checked_add(1)
            .ok_or_else(|| io::Error::new(io::ErrorKind::Other, "Send nonce overflow"))?;
        let ciphertext = self
            .c2s
            .encrypt(&nonce, plain)
            .map_err(|_| io::Error::new(io::ErrorKind::Other, "AES-GCM encrypt failed"))?;
        let len = u32::try_from(ciphertext.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Frame too large"))?;
        if (len as usize) < TAG_LEN || (len as usize) > MAX_FRAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid outgoing frame length",
            ));
        }
        self.write_buf.reserve(4 + ciphertext.len());
        self.write_buf.extend_from_slice(&len.to_be_bytes());
        self.write_buf.extend_from_slice(&ciphertext);
        Ok(())
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for DirectChannel<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.plain_pos < self.plain_buf.len() {
            let remaining = self.plain_buf.len() - self.plain_pos;
            let to_copy = remaining.min(buf.remaining());
            buf.put_slice(&self.plain_buf[self.plain_pos..self.plain_pos + to_copy]);
            self.plain_pos += to_copy;
            if self.plain_pos == self.plain_buf.len() {
                self.plain_buf.clear();
                self.plain_pos = 0;
            }
            return Poll::Ready(Ok(()));
        }

        loop {
            if self.enc_buf.len() >= 4 {
                let len = u32::from_be_bytes([
                    self.enc_buf[0],
                    self.enc_buf[1],
                    self.enc_buf[2],
                    self.enc_buf[3],
                ]) as usize;
                if !(TAG_LEN..=MAX_FRAME).contains(&len) {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Bad frame length",
                    )));
                }
                if self.enc_buf.len() >= 4 + len {
                    let frame: Vec<u8> = self.enc_buf.drain(..4 + len).collect();
                    let nonce = make_nonce(self.recv_counter);
                    self.recv_counter = self.recv_counter.checked_add(1).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::Other, "Recv nonce overflow")
                    })?;
                    let plain = self.s2c.decrypt(&nonce, &frame[4..]).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "Frame decryption failed")
                    })?;
                    if plain.is_empty() {
                        continue;
                    }
                    let to_copy = plain.len().min(buf.remaining());
                    buf.put_slice(&plain[..to_copy]);
                    if to_copy < plain.len() {
                        self.plain_buf = plain;
                        self.plain_pos = to_copy;
                    }
                    return Poll::Ready(Ok(()));
                }
            }

            let mut tmp = [0u8; 16384];
            let mut read_buf = ReadBuf::new(&mut tmp);
            match Pin::new(&mut self.inner).poll_read(cx, &mut read_buf) {
                Poll::Ready(Ok(())) => {
                    let filled = read_buf.filled();
                    if filled.is_empty() {
                        if !self.enc_buf.is_empty() {
                            return Poll::Ready(Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "Truncated encrypted frame",
                            )));
                        }
                        return Poll::Ready(Ok(()));
                    }
                    self.enc_buf.extend_from_slice(filled);
                }
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for DirectChannel<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        // 先把先前未发完的字节（含初始 32 字节公钥或上一帧）冲刷掉。
        if self.write_pos < self.write_buf.len() {
            match self.flush_write_buf(cx) {
                Poll::Ready(Ok(())) => {}
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Pending => return Poll::Pending,
            }
        }

        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }

        let n = buf.len().min(MAX_CHUNK);
        if let Err(e) = self.encrypt_and_queue(&buf[..n]) {
            return Poll::Ready(Err(e));
        }

        match self.flush_write_buf(cx) {
            Poll::Ready(Ok(())) | Poll::Pending => Poll::Ready(Ok(n)),
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.flush_write_buf(cx) {
            Poll::Ready(Ok(())) => Pin::new(&mut self.inner).poll_flush(cx),
            other => other,
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.flush_write_buf(cx) {
            Poll::Ready(Ok(())) => Pin::new(&mut self.inner).poll_shutdown(cx),
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use x25519_dalek::StaticSecret;

    #[test]
    fn parse_server_key_validates_strict_base64url() {
        let secret = StaticSecret::random_from_rng(OsRng);
        let pub_bytes = PublicKey::from(&secret).to_bytes();
        let encoded = URL_SAFE_NO_PAD.encode(pub_bytes);
        assert_eq!(encoded.len(), 43);
        assert_eq!(parse_server_key(&encoded).unwrap(), pub_bytes);

        assert!(parse_server_key("").is_err());
        assert!(parse_server_key(&format!("{encoded}=")).is_err());
        assert!(parse_server_key(&encoded[..42]).is_err());
        assert!(parse_server_key(&format!("{}!", &encoded[..42])).is_err());
    }

    #[tokio::test]
    async fn round_trip_small_and_multi_frame_payloads() {
        let server_secret = StaticSecret::random_from_rng(OsRng);
        let server_pub = PublicKey::from(&server_secret).to_bytes();

        let (client_io, mut server_io) = tokio::io::duplex(4096);
        let mut client = DirectChannel::new(client_io, server_pub).unwrap();

        let mut payload = Vec::with_capacity(MAX_CHUNK * 2 + 1234);
        for i in 0..(MAX_CHUNK * 2 + 1234) {
            payload.push((i % 251) as u8);
        }
        let expected_c2s = payload.clone();
        let expected_s2c: Vec<u8> = payload.iter().rev().copied().collect();
        let server_send = expected_s2c.clone();

        let server_task = tokio::spawn(async move {
            // 1. 读取客户端 32 字节临时公钥并协商相同的会话密钥（方向相反）
            let mut client_pub = [0u8; 32];
            server_io.read_exact(&mut client_pub).await.unwrap();
            let shared = server_secret.diffie_hellman(&PublicKey::from(client_pub));
            let (c2s_key, s2c_key) = derive_keys(shared.as_bytes()).unwrap();
            let c2s = Aes256Gcm::new_from_slice(&c2s_key).unwrap();
            let s2c = Aes256Gcm::new_from_slice(&s2c_key).unwrap();

            // 2. 解密客户端发来的所有帧
            let mut received = Vec::new();
            let mut recv_counter = 0u64;
            while received.len() < expected_c2s.len() {
                let mut len_buf = [0u8; 4];
                server_io.read_exact(&mut len_buf).await.unwrap();
                let len = u32::from_be_bytes(len_buf) as usize;
                let mut frame = vec![0u8; len];
                server_io.read_exact(&mut frame).await.unwrap();
                let plain = c2s.decrypt(&make_nonce(recv_counter), frame.as_slice()).unwrap();
                recv_counter += 1;
                received.extend_from_slice(&plain);
            }
            assert_eq!(received, expected_c2s);

            // 3. 分帧加密回传响应
            let mut send_counter = 0u64;
            for chunk in server_send.chunks(32768) {
                let ct = s2c.encrypt(&make_nonce(send_counter), chunk).unwrap();
                send_counter += 1;
                let len = (ct.len() as u32).to_be_bytes();
                server_io.write_all(&len).await.unwrap();
                server_io.write_all(&ct).await.unwrap();
            }
            server_io.flush().await.unwrap();
            server_io.shutdown().await.unwrap();
        });

        // 客户端先发小消息再发跨帧大消息
        client.write_all(&payload[..17]).await.unwrap();
        client.write_all(&payload[17..]).await.unwrap();
        client.flush().await.unwrap();

        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        server_task.await.unwrap();
        assert_eq!(response, expected_s2c);
    }

    #[tokio::test]
    async fn tampered_frame_fails_decryption() {
        let server_secret = StaticSecret::random_from_rng(OsRng);
        let server_pub = PublicKey::from(&server_secret).to_bytes();

        let (client_io, mut server_io) = tokio::io::duplex(4096);
        let mut client = DirectChannel::new(client_io, server_pub).unwrap();

        let server_task = tokio::spawn(async move {
            let mut client_pub = [0u8; 32];
            server_io.read_exact(&mut client_pub).await.unwrap();
            let shared = server_secret.diffie_hellman(&PublicKey::from(client_pub));
            let (_c2s_key, s2c_key) = derive_keys(shared.as_bytes()).unwrap();
            let s2c = Aes256Gcm::new_from_slice(&s2c_key).unwrap();

            let mut ct = s2c.encrypt(&make_nonce(0), b"hello".as_slice()).unwrap();
            ct[0] ^= 0x01; // 篡改密文
            server_io
                .write_all(&(ct.len() as u32).to_be_bytes())
                .await
                .unwrap();
            server_io.write_all(&ct).await.unwrap();
            server_io.flush().await.unwrap();
        });

        client.flush().await.unwrap();
        let mut buf = [0u8; 16];
        let err = client.read(&mut buf).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        server_task.await.unwrap();
    }
}
