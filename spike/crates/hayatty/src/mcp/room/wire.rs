//! Each TCP link has its own Noise session. The two users compare the
//! handshake fingerprint before either endpoint sends a name or any chat.
use super::Frame;
use snow::{Builder, Keypair, TransportState};
use std::{
    io::{self, ErrorKind},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const NOISE: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
const MAX_FRAME: usize = 12 * 1024;

pub(super) fn keys() -> io::Result<Keypair> {
    Builder::new(NOISE.parse().map_err(io::Error::other)?)
        .generate_keypair()
        .map_err(io::Error::other)
}

pub(super) async fn read(input: &mut (impl AsyncRead + Unpin)) -> io::Result<Vec<u8>> {
    let n = input.read_u16().await? as usize;
    if !(16..=MAX_FRAME).contains(&n) {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut data = vec![0; n];
    input.read_exact(&mut data).await?;
    Ok(data)
}

async fn write(out: &mut (impl AsyncWrite + Unpin), data: &[u8]) -> io::Result<()> {
    if data.len() > MAX_FRAME {
        return Err(ErrorKind::InvalidInput.into());
    }
    out.write_u16(data.len() as u16).await?;
    out.write_all(data).await
}

pub(super) struct Link {
    cipher: TransportState,
    pub key: [u8; 32],
    pub code: u128,
}

impl Link {
    pub async fn handshake(
        stream: &mut TcpStream,
        keys: &Keypair,
        initiator: bool,
    ) -> io::Result<Self> {
        let builder = Builder::new(NOISE.parse().map_err(io::Error::other)?)
            .prologue(b"hayatty/room/1")
            .map_err(io::Error::other)?
            .local_private_key(&keys.private)
            .map_err(io::Error::other)?;
        let mut hs = if initiator {
            builder.build_initiator()
        } else {
            builder.build_responder()
        }
        .map_err(io::Error::other)?;
        let mut buf = [0; 256];
        for turn in [true, false, true] {
            if initiator == turn {
                let n = hs.write_message(&[], &mut buf).map_err(io::Error::other)?;
                write(stream, &buf[..n]).await?;
            } else {
                let data = read(stream).await?;
                if data.len() > buf.len()
                    || hs.read_message(&data, &mut buf).map_err(io::Error::other)? != 0
                {
                    return Err(ErrorKind::InvalidData.into());
                }
            }
        }
        let code = u128::from_be_bytes(hs.get_handshake_hash()[..16].try_into().unwrap());
        let key = hs
            .get_remote_static()
            .and_then(|k| k.try_into().ok())
            .ok_or(ErrorKind::InvalidData)?;
        Ok(Self {
            cipher: hs.into_transport_mode().map_err(io::Error::other)?,
            code,
            key,
        })
    }

    pub async fn send(
        &mut self,
        out: &mut (impl AsyncWrite + Unpin),
        frame: &Frame,
    ) -> io::Result<()> {
        let data = serde_json::to_vec(frame)?;
        let mut encrypted = vec![0; data.len() + 16];
        let size = self
            .cipher
            .write_message(&data, &mut encrypted)
            .map_err(io::Error::other)?;
        timeout(Duration::from_secs(5), write(out, &encrypted[..size])).await?
    }

    pub fn decode(&mut self, data: &[u8]) -> io::Result<Frame> {
        let mut plain = vec![0; data.len()];
        let n = self
            .cipher
            .read_message(data, &mut plain)
            .map_err(io::Error::other)?;
        Ok(serde_json::from_slice(&plain[..n])?)
    }
}
