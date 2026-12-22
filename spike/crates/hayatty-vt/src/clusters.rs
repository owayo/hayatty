//! Positions of cells with more than one scalar. Ordinary text needs no table.
//! Keep the widths chosen at print time, including mixed DECSET 2027 modes.
use crate::{Cell, WidthKind, width::char_width};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cluster {
    pub(crate) byte: u32,
    pub(crate) len: u8,
    pub(crate) width: u8,
}

impl Cluster {
    pub(crate) fn new(byte: usize, text: &str, cell: Cell) -> Self {
        Self {
            byte: byte as u32,
            len: text.len() as u8,
            width: if cell.kind() == WidthKind::WideLeft {
                2
            } else {
                1
            },
        }
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Clusters<'a> {
    origin: u32,
    entries: &'a [Cluster],
}

impl<'a> Clusters<'a> {
    pub(crate) fn new(entries: &'a [Cluster]) -> Self {
        Self { origin: 0, entries }
    }

    pub(crate) fn range(self, from: u32, to: u32) -> Self {
        let origin = self.origin + from;
        let first = self.entries.partition_point(|c| c.byte < origin);
        let entries = &self.entries[first..];
        let end = entries.partition_point(|c| c.byte < self.origin + to);
        Self {
            origin,
            entries: &entries[..end],
        }
    }

    pub(crate) fn append_to(self, out: &mut Vec<Cluster>, byte: usize) {
        out.extend(self.entries.iter().map(|c| Cluster {
            byte: (c.byte - self.origin) + byte as u32,
            ..*c
        }));
    }

    pub(crate) fn is_empty(self) -> bool {
        self.entries.is_empty()
    }

    /// Resume after a byte prefix already consumed by the cell iterator.
    pub fn cells_from<'t>(
        self,
        text: &'t str,
        byte: usize,
    ) -> impl Iterator<Item = (&'t str, u8)> + use<'a, 't> {
        let suffix = if byte == 0 {
            self
        } else {
            self.range(byte as u32, text.len() as u32)
        };
        suffix.cells(text.get(byte..).unwrap_or_default())
    }

    /// Original cell text and width, in screen order.
    pub fn cells<'t>(
        mut self,
        mut text: &'t str,
    ) -> impl Iterator<Item = (&'t str, u8)> + use<'a, 't> {
        std::iter::from_fn(move || {
            let (len, width) = match self.entries.first() {
                Some(c) if c.byte == self.origin => {
                    self.entries = &self.entries[1..];
                    (usize::from(c.len), c.width)
                }
                _ => {
                    let c = text.chars().next()?;
                    (c.len_utf8(), char_width(c))
                }
            };
            let (unit, rest) = text.split_at_checked(len)?;
            text = rest;
            self.origin += len as u32;
            Some((unit, width))
        })
    }
}
