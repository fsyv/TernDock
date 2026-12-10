const MAX_REPORT: usize = 24 * 1024;

#[derive(Default)]
pub(super) struct ReportStream {
    pending: String,
    dropping: bool,
}

impl ReportStream {
    pub(super) fn consume(
        &mut self,
        prefix: &str,
        chunk: &str,
        mut report: impl FnMut(&str),
    ) -> String {
        let mut buffered = std::mem::take(&mut self.pending);
        buffered.push_str(chunk);
        let mut input = buffered.as_str();
        let mut output = String::new();
        while !input.is_empty() {
            if self.dropping {
                let Some((_, end)) = terminator(input) else {
                    self.keep_escape(input);
                    return output;
                };
                input = &input[end..];
                self.dropping = false;
                continue;
            }
            let Some(start) = input.find(prefix) else {
                let split = (1..prefix.len())
                    .rev()
                    .find_map(|length| {
                        let start = input.len().checked_sub(length)?;
                        prefix.starts_with(input.get(start..)?).then_some(start)
                    })
                    .unwrap_or(input.len());
                output.push_str(&input[..split]);
                self.pending.push_str(&input[split..]);
                return output;
            };
            output.push_str(&input[..start]);
            input = &input[start + prefix.len()..];
            let Some((start, end)) = terminator(input) else {
                if within_limit(input) {
                    self.pending.push_str(prefix);
                    self.pending.push_str(input);
                } else {
                    self.dropping = true;
                    self.keep_escape(input);
                }
                return output;
            };
            if within_limit(&input[..start]) {
                report(&input[..start]);
            }
            input = &input[end..];
        }
        output
    }

    fn keep_escape(&mut self, input: &str) {
        if input.ends_with('\x1b') {
            self.pending.push('\x1b');
        }
    }
}

fn within_limit(value: &str) -> bool {
    value.encode_utf16().take(MAX_REPORT + 1).count() <= MAX_REPORT
}

fn terminator(input: &str) -> Option<(usize, usize)> {
    let bytes = input.as_bytes();
    bytes
        .iter()
        .enumerate()
        .find_map(|(index, byte)| match byte {
            b'\x07' => Some((index, index + 1)),
            b'\x1b' if bytes.get(index + 1) == Some(&b'\\') => Some((index, index + 2)),
            _ => None,
        })
}
