// Shared by native tests and platform-independent parser regressions; not production code.
#[derive(Default)]
pub(super) struct CursorQueries(Vec<u8>);
impl CursorQueries {
    pub(super) fn feed(&mut self, bytes: &[u8]) -> usize {
        self.0.extend_from_slice(bytes);
        let mut count = 0;
        while let Some(pos) = self.0.windows(4).position(|s| s == b"\x1b[6n") {
            count += 1;
            self.0.drain(..pos + 4);
        }
        let discard = self.0.len().saturating_sub(3);
        self.0.drain(..discard);
        count
    }
}

#[test]
fn cursor_queries_cover_every_split_and_multiple_queries() {
    let query = b"\x1b[6n";
    for split in 0..=query.len() {
        let mut parser = CursorQueries::default();
        assert_eq!(
            parser.feed(&query[..split]) + parser.feed(&query[split..]),
            1
        );
        assert_eq!(parser.feed(b"plain output"), 0);
    }
    let mut parser = CursorQueries::default();
    assert_eq!(query.iter().map(|b| parser.feed(&[*b])).sum::<usize>(), 1);
    assert_eq!(parser.feed(b"text\x1b[6n\x1b[6n\x1b["), 2);
    assert_eq!(parser.feed(b"6n"), 1);
}
