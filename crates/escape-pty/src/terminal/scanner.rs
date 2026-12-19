//! OSC terminal title scanner and `ConPTY` startup filter.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum TitleState {
    #[default]
    Ground,
    Esc,
    Csi,
    OscParams,
    OscText,
    OscEsc,
    StringBody,
    StringEsc,
}

/// Extracts xterm title reports (OSC 0/1/2) across chunk boundaries.
///
/// The scanner is per-terminal and sees every raw chunk; it does not affect
/// the bytes retained for snapshots.
#[derive(Debug, Default)]
pub(super) struct TitleScanner {
    state: TitleState,
    params: Vec<u8>,
    text: Vec<u8>,
    overflow: bool,
}

impl TitleScanner {
    pub(super) fn feed(&mut self, input: &[u8]) -> Vec<String> {
        let mut titles = Vec::new();
        for &byte in input {
            match self.state {
                TitleState::Ground => {
                    if byte == 0x1B {
                        self.state = TitleState::Esc;
                    }
                }
                TitleState::Esc => match byte {
                    b']' => {
                        self.params.clear();
                        self.text.clear();
                        self.overflow = false;
                        self.state = TitleState::OscParams;
                    }
                    b'[' => self.state = TitleState::Csi,
                    // Skip DCS (P), SOS (X), PM (^), and APC (_) payloads until ST/BEL.
                    b'P' | b'X' | b'^' | b'_' => self.state = TitleState::StringBody,
                    0x1B => {}
                    _ => self.state = TitleState::Ground,
                },
                TitleState::StringBody => {
                    if byte == 0x07 {
                        self.state = TitleState::Ground;
                    } else if byte == 0x1B {
                        self.state = TitleState::StringEsc;
                    }
                }
                TitleState::StringEsc => {
                    if byte == b'\\' {
                        self.state = TitleState::Ground;
                    } else if byte != 0x1B {
                        self.state = TitleState::StringBody;
                    }
                }
                TitleState::Csi => {
                    if (0x40..=0x7E).contains(&byte) {
                        self.state = TitleState::Ground;
                    } else if byte == 0x1B {
                        self.state = TitleState::Esc;
                    }
                }
                TitleState::OscParams => match byte {
                    b';' => self.state = TitleState::OscText,
                    0x07 => self.state = TitleState::Ground,
                    0x1B => self.state = TitleState::OscEsc,
                    _ if self.params.len() < 8 => self.params.push(byte),
                    _ => {}
                },
                TitleState::OscText => match byte {
                    0x07 => {
                        if let Some(title) = self.finish() {
                            titles.push(title);
                        }
                        self.state = TitleState::Ground;
                    }
                    0x1B => self.state = TitleState::OscEsc,
                    _ => self.push_text(byte),
                },
                TitleState::OscEsc => {
                    if byte == b'\\' {
                        if let Some(title) = self.finish() {
                            titles.push(title);
                        }
                        self.state = TitleState::Ground;
                    } else {
                        self.state = TitleState::OscText;
                        self.push_text(byte);
                    }
                }
            }
        }
        titles
    }

    fn push_text(&mut self, byte: u8) {
        if self.overflow {
            return;
        }
        if self.text.len() < 256 {
            self.text.push(byte);
        } else {
            self.overflow = true;
        }
    }

    fn finish(&mut self) -> Option<String> {
        let params = std::mem::take(&mut self.params);
        let text = std::mem::take(&mut self.text);
        self.overflow = false;
        if !matches!(params.as_slice(), b"0" | b"1" | b"2") {
            return None;
        }
        let title = String::from_utf8_lossy(&text).trim().to_string();
        (!title.is_empty()).then_some(title)
    }
}

#[cfg(windows)]
#[derive(Debug, Default)]
pub(super) struct ConPtyStartup {
    carry: Vec<u8>,
    done: bool,
}

/// `ConPTY` (portable-pty uses `PSEUDOCONSOLE_INHERIT_CURSOR`) emits `ESC[6n`
/// before the child starts and withholds output until the attached terminal
/// answers with a cursor position. We are the attached terminal, so answer
/// once with the top-left position and keep the query out of the output stream;
/// later queries belong to the real WS client.
#[cfg(windows)]
impl ConPtyStartup {
    /// `None` means "pass the chunk through untouched".
    pub(super) fn process(&mut self, chunk: &[u8]) -> (Option<Vec<u8>>, bool) {
        if self.done {
            return (None, false);
        }
        let mut data = std::mem::take(&mut self.carry);
        data.extend_from_slice(chunk);
        let initialized = data.windows(7).any(|window| window == b"\x1b[?9001");
        let mut output = Vec::with_capacity(data.len());
        let mut answered = false;
        let mut index = 0;
        while index < data.len() {
            if data[index] == 0x1b {
                let rest = &data[index..];
                if rest.starts_with(b"\x1b[6n") {
                    answered = true;
                    index += 4;
                    continue;
                }
                if rest.len() < 4 && b"\x1b[6n".starts_with(rest) {
                    break;
                }
            }
            output.push(data[index]);
            index += 1;
        }
        self.carry = data[index..].to_vec();
        if initialized || answered {
            self.done = true;
            output.extend_from_slice(&self.carry);
            self.carry.clear();
        }
        (Some(output), answered)
    }
}

#[cfg(test)]
mod tests {
    use super::TitleScanner;

    #[test]
    fn scans_titles_across_chunks() {
        let mut scanner = TitleScanner::default();
        assert!(scanner.feed(b"\x1b]2;my ").is_empty());
        assert_eq!(scanner.feed(b"title\x07"), vec!["my title"]);
        // Non-title OSC is ignored.
        assert!(scanner.feed(b"\x1b]8;;http://x\x07").is_empty());
        // BEL and ST terminators both work.
        assert_eq!(scanner.feed(b"\x1b]0;a\x1b\\"), vec!["a"]);
    }

    #[cfg(windows)]
    #[test]
    fn answers_and_filters_the_conpty_cursor_query() {
        use super::ConPtyStartup;

        let mut startup = ConPtyStartup::default();
        assert_eq!(
            startup.process(b"\x1b[6n\x1b[?9001h"),
            (Some(b"\x1b[?9001h".to_vec()), true)
        );
        // Already initialised: later queries are for the real client.
        assert_eq!(startup.process(b"\x1b[6n"), (None, false));

        let mut split = ConPtyStartup::default();
        assert_eq!(split.process(b"\x1b[6"), (Some(Vec::new()), false));
        assert_eq!(split.process(b"nok"), (Some(b"ok".to_vec()), true));
    }
}
