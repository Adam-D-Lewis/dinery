//! What a session's program printed, kept for viewers that attach later,
//! with the terminal's size at each point of it. A replay sets the
//! viewer's terminal to each size before the output written at it, as a
//! viewer that watched it live saw it: replayed at one width, a redraw a
//! program made for another width lands on the wrong rows and stays there.

use crate::modes::Modes;
use dine_proto::term::TermFrame;

pub struct History {
    bytes: Vec<u8>,
    /// The size at the start of `bytes`.
    first: Size,
    /// Each later size, from its offset in `bytes` on, oldest first.
    changes: Vec<(usize, Size)>,
    /// The modes the output cut from the front set.
    trimmed: Modes,
    /// The most bytes kept.
    cap: usize,
    /// How many bytes were cut from the front.
    gone: u64,
}

type Size = (u16, u16);

impl History {
    pub fn new(cols: u16, rows: u16, cap: usize) -> History {
        History {
            bytes: Vec::new(),
            first: (cols, rows),
            changes: Vec::new(),
            trimmed: Modes::default(),
            cap,
            gone: 0,
        }
    }

    /// The terminal's size now.
    pub fn size(&self) -> Size {
        self.changes.last().map_or(self.first, |&(_, s)| s)
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
        let Some(cut) = self.bytes.len().checked_sub(self.cap).filter(|&c| c > 0) else {
            return;
        };
        self.trimmed.feed(&self.bytes[..cut]);
        self.bytes.drain(..cut);
        self.gone += cut as u64;
        let gone = self.changes.partition_point(|&(at, _)| at <= cut);
        if let Some(&(_, s)) = self.changes[..gone].last() {
            self.first = s;
        }
        self.changes.drain(..gone);
        for (at, _) in &mut self.changes {
            *at -= cut;
        }
    }

    /// The terminal is `cols` by `rows` from here on.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        let at = self.bytes.len();
        // Sizes with no output between them: only the last one shows.
        while self.changes.last().is_some_and(|&(a, _)| a == at) {
            self.changes.pop();
        }
        if at == 0 {
            self.first = (cols, rows);
        } else if self.size() != (cols, rows) {
            self.changes.push((at, (cols, rows)));
        }
    }

    /// The frames that bring a fresh terminal to where this one is: the
    /// modes cut off, then each size followed by the output written at it.
    pub fn replay(&self) -> Vec<TermFrame> {
        let modes = TermFrame::data_frames(&self.modes()).collect();
        [modes, self.after(0)].concat()
    }

    /// The sequences for the modes in effect where the kept output starts.
    pub fn modes(&self) -> Vec<u8> {
        self.trimmed.preamble()
    }

    /// How many bytes were printed before the ones kept.
    pub fn start(&self) -> u64 {
        self.gone
    }

    /// How many bytes were printed.
    pub fn end(&self) -> u64 {
        self.gone + self.bytes.len() as u64
    }

    /// The output after the first `n` bytes printed, with its sizes. None
    /// when some of that is no longer kept, or `n` were never printed.
    pub fn since(&self, n: u64) -> Option<Vec<TermFrame>> {
        let skip = usize::try_from(n.checked_sub(self.gone)?).ok()?;
        (skip <= self.bytes.len()).then(|| self.after(skip))
    }

    /// The kept output but its first `skip` bytes, from the size there on.
    pub fn after(&self, skip: usize) -> Vec<TermFrame> {
        let resize = |(cols, rows): Size| TermFrame::Resize { cols, rows };
        let past = self.changes.partition_point(|&(at, _)| at <= skip);
        let size = self.changes[..past].last().map_or(self.first, |&(_, s)| s);
        let mut out = vec![resize(size)];
        let mut from = skip;
        for &(at, size) in &self.changes[past..] {
            out.extend(TermFrame::data_frames(&self.bytes[from..at]));
            out.push(resize(size));
            from = at;
        }
        out.extend(TermFrame::data_frames(&self.bytes[from..]));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(frames: &[TermFrame]) -> Vec<String> {
        frames
            .iter()
            .map(|f| match f {
                TermFrame::Resize { cols, rows } => format!("{cols}x{rows}"),
                TermFrame::Data(d) => String::from_utf8_lossy(d).into_owned(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn each_part_follows_the_size_it_was_written_at() {
        let mut h = History::new(80, 24, 1000);
        h.push(b"wide ");
        h.resize(40, 30);
        h.push(b"narrow ");
        h.resize(80, 24);
        assert_eq!(
            shown(&h.replay()),
            ["80x24", "wide ", "40x30", "narrow ", "80x24"]
        );
        assert_eq!(h.size(), (80, 24));
    }

    #[test]
    fn sizes_with_no_output_between_them_leave_only_the_last() {
        let mut h = History::new(80, 24, 1000);
        h.resize(100, 50);
        h.push(b"a");
        h.resize(40, 30);
        h.resize(60, 20);
        h.resize(80, 24);
        h.resize(80, 24);
        h.push(b"b");
        assert_eq!(shown(&h.replay()), ["100x50", "a", "80x24", "b"]);
    }

    #[test]
    fn trimming_keeps_the_size_in_effect_where_the_output_now_starts() {
        let mut h = History::new(80, 24, 6);
        h.push(b"aaaa");
        h.resize(40, 30);
        h.push(b"bbbb");
        h.resize(60, 20);
        h.push(b"c");
        assert_eq!(
            shown(&h.replay()),
            ["80x24", "a", "40x30", "bbbb", "60x20", "c"]
        );
        h.push(b"ddddddd");
        assert_eq!(shown(&h.replay()), ["60x20", "dddddd"]);
        assert_eq!(h.size(), (60, 20));
    }

    #[test]
    fn a_viewer_that_has_some_of_it_gets_the_rest_at_its_sizes() {
        let mut h = History::new(80, 24, 6);
        h.push(b"aaaa");
        h.resize(40, 30);
        h.push(b"bb");
        let since = |h: &History, n| h.since(n).map(|f| shown(&f));
        assert_eq!(since(&h, 0).unwrap(), ["80x24", "aaaa", "40x30", "bb"]);
        assert_eq!(since(&h, 3).unwrap(), ["80x24", "a", "40x30", "bb"]);
        assert_eq!(since(&h, 4).unwrap(), ["40x30", "bb"]);
        assert_eq!(since(&h, 6).unwrap(), ["40x30"]);
        assert_eq!(since(&h, 7), None, "never printed");
        h.push(b"ccc");
        assert_eq!(h.start(), 3);
        assert_eq!(since(&h, 2), None, "no longer kept");
        assert_eq!(since(&h, 3).unwrap(), ["80x24", "a", "40x30", "bbccc"]);
        assert_eq!(since(&h, 8).unwrap(), ["40x30", "c"]);
    }

    #[test]
    fn modes_set_by_trimmed_output_come_first() {
        let mut h = History::new(80, 24, 4);
        h.push(b"\x1b[?1049hxxxxxxxxx");
        assert_eq!(shown(&h.replay()), ["\x1b[?1049h", "80x24", "xxxx"]);
    }
}
