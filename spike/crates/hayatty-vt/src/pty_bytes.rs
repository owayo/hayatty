//! PTY とやり取りするバイト列。短い入力や応答はキューの要素に直接収める。

/// 15 バイトまでは値の中に持ち、超えた時点でだけヒープに移す。
/// 貼り付けなどで既に確保した `Vec` は [`Self::Owned`] でそのまま渡せる。
pub enum PtyBytes {
    #[non_exhaustive]
    Inline {
        len: u8,
        bytes: [u8; PtyBytes::INLINE],
    },
    Owned(Vec<u8>),
}

impl Default for PtyBytes {
    fn default() -> Self {
        Self::copy(&[])
    }
}

impl PtyBytes {
    pub const INLINE: usize = 15;

    #[inline]
    pub fn copy(data: &[u8]) -> Self {
        if data.len() > Self::INLINE {
            return Self::Owned(data.to_vec());
        }
        let mut bytes = [0; Self::INLINE];
        bytes[..data.len()].copy_from_slice(data);
        Self::Inline {
            len: data.len() as u8,
            bytes,
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Inline { len, bytes } => &bytes[..usize::from(*len)],
            Self::Owned(data) => data,
        }
    }

    pub(crate) fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Inline { .. } => self.as_slice().to_vec(),
            Self::Owned(data) => data,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => usize::from(*len),
            Self::Owned(data) => data.len(),
        }
    }

    pub(crate) fn truncate(&mut self, size: usize) {
        match self {
            Self::Inline { len, .. } => *len = size.min(usize::from(*len)) as u8,
            Self::Owned(data) => data.truncate(size),
        }
    }

    #[inline]
    pub(crate) fn reserve(&mut self, more: usize) {
        match self {
            Self::Owned(data) => data.reserve(more),
            Self::Inline { len, bytes } => {
                let used = usize::from(*len);
                if used + more > Self::INLINE {
                    let mut data = Vec::with_capacity(used + more);
                    data.extend_from_slice(&bytes[..used]);
                    *self = Self::Owned(data);
                }
            }
        }
    }

    #[inline]
    pub fn append(&mut self, more: &[u8]) {
        if matches!(self, Self::Inline { .. }) {
            self.reserve(more.len());
        }
        match self {
            Self::Owned(data) => data.extend_from_slice(more),
            Self::Inline { len, bytes } => {
                let used = usize::from(*len);
                bytes[used..used + more.len()].copy_from_slice(more);
                *len += more.len() as u8;
            }
        }
    }
}

impl std::fmt::Write for PtyBytes {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        self.append(text.as_bytes());
        Ok(())
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<PtyBytes>() == size_of::<Vec<u8>>());
