//! The lines of a source file, as the model counts them.

/// The byte offset of each line, by slang's rule for what ends one, which the model's line
/// numbers follow: CRLF, LFCR, LF or CR, and nothing else that Unicode calls a line end.
/// `splitLines` in `app/src/source.ts` has to split the text the same way.
pub fn line_starts(bytes: &[u8]) -> Vec<usize> {
    let mut starts = vec![0];
    let mut at = 0;
    while let Some(n) = bytes[at..].iter().position(|b| matches!(b, b'\r' | b'\n')) {
        at += n;
        at += match bytes[at..] {
            [b'\r', b'\n', ..] | [b'\n', b'\r', ..] => 2,
            _ => 1,
        };
        starts.push(at);
    }
    starts
}
