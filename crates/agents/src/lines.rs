use tokio::io::{AsyncBufRead, AsyncBufReadExt};

#[derive(Debug, PartialEq)]
pub enum Line {
    Text(Vec<u8>),
    /// Longer than the limit. Its content is dropped so that it cannot fill the memory.
    TooLong,
}

/// Reads up to the next newline. A last line without one is returned too.
pub async fn next_line<R: AsyncBufRead + Unpin>(
    r: &mut R,
    max: usize,
) -> std::io::Result<Option<Line>> {
    let mut line = Vec::new();
    let mut too_long = false;
    let mut any = false;
    loop {
        let buf = r.fill_buf().await?;
        if buf.is_empty() {
            break;
        }
        any = true;
        let end = buf.iter().position(|&b| b == b'\n');
        let part = &buf[..end.unwrap_or(buf.len())];
        if too_long || line.len() + part.len() > max {
            too_long = true;
            line = Vec::new();
        } else {
            line.extend_from_slice(part);
        }
        let used = part.len() + usize::from(end.is_some());
        r.consume(used);
        if end.is_some() {
            break;
        }
    }
    Ok(any.then_some(if too_long { Line::TooLong } else { Line::Text(line) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn splits_limits_and_keeps_the_last_line() {
        // A 3-byte buffer makes every line arrive in pieces.
        let mut r = BufReader::with_capacity(3, &b"ab\n\n123456789\ncdef\nend"[..]);
        let mut got = Vec::new();
        while let Some(l) = next_line(&mut r, 5).await.unwrap() {
            got.push(match l {
                Line::Text(t) => String::from_utf8(t).unwrap(),
                Line::TooLong => "TOO LONG".into(),
            });
        }
        assert_eq!(got, ["ab", "", "TOO LONG", "cdef", "end"]);
    }
}
