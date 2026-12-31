// Sentence-shaped caption lines for the live streaming path.
//
// The stream worker used to finalize one line per model chunk (1.12 s at the
// default parakeet geometry), which surfaced as "我们把。" / "一下目前不准。"
// fragments, and it keyed every line on transcribe-cpp's committed prefix,
// which can stop advancing for the rest of a parakeet stream. This assembler
// cuts lines from the stream's stable text instead: the open line grows in
// place and becomes final on a sentence end, a pause, or a length cap.

/// A pause this long (stream audio time) closes the open line. Stream
/// positions advance one model chunk at a time (1.12 s by default), so this
/// takes two empty chunks: a single empty chunk is a hesitation, not a pause.
const IDLE_FINALIZE_MS: u64 = 1_500;
/// Longest open line, in chars, before it is cut.
const MAX_LINE_CHARS: usize = 80;
/// A soft break earlier than this would leave a stub line; cut hard instead.
const MIN_SOFT_CUT_CHARS: usize = 20;

const SOFT_BREAKS: &[char] = &[',', '，', '、', ';', '；', ':', '：', ' '];
const CLOSERS: &[char] = &['"', '\'', '”', '’', '」', '』', ')', '）', '】', '》'];

/// One caption line that will not change any more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalLine {
    pub text: String,
    /// Session-relative span on the stream timeline (ms).
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Debug, Default)]
pub struct LineAssembler {
    /// Stable text already handed out as final lines (or dropped as
    /// punctuation-only); a prefix of the stable text it was cut from.
    finalized: String,
    /// Stable text after `finalized`: the open line, raw.
    open: String,
    open_start_ms: u64,
    /// Stream position when the open line last grew.
    last_growth_ms: u64,
    /// Stream position after the previous feed, i.e. where the audio of the
    /// next chunk starts.
    prev_audio_ms: u64,
}

impl LineAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take the stream's stable text after a feed that changed it; `audio_ms`
    /// is the stream position that text covers. Returns the lines that just
    /// became final, oldest first.
    pub fn update(&mut self, stable: &str, audio_ms: u64) -> Vec<FinalLine> {
        let start = self.resync(stable);
        let open = &stable[start..];
        let was_empty = !has_content(&self.open);
        if open.len() > self.open.len() {
            self.last_growth_ms = audio_ms;
        }
        self.open = open.to_string();
        if was_empty && has_content(&self.open) {
            self.open_start_ms = self.prev_audio_ms;
        }

        let mut out = Vec::new();
        loop {
            if let Some(cut) = sentence_end(&self.open) {
                self.close_prefix(cut, &mut out);
            } else if self.open.chars().count() > MAX_LINE_CHARS {
                let cut = length_cut(&self.open);
                self.close_prefix(cut, &mut out);
            } else {
                break;
            }
        }
        self.prev_audio_ms = audio_ms;
        out
    }

    /// Advance the stream position on a feed that changed no text; closes the
    /// open line once it has been idle for [`IDLE_FINALIZE_MS`].
    pub fn tick(&mut self, audio_ms: u64) -> Option<FinalLine> {
        let mut out = Vec::new();
        if has_content(&self.open) && audio_ms >= self.last_growth_ms + IDLE_FINALIZE_MS {
            self.close_prefix(self.open.len(), &mut out);
        }
        self.prev_audio_ms = audio_ms;
        out.pop()
    }

    /// End of stream: take the settled text and close whatever is still open.
    pub fn finish(&mut self, stable: &str, audio_ms: u64) -> Vec<FinalLine> {
        let mut out = self.update(stable, audio_ms);
        self.close_prefix(self.open.len(), &mut out);
        out
    }

    /// The open (still rewriting) line for live display, and its start.
    pub fn open_line(&self) -> (&str, u64) {
        (clean(&self.open), self.open_start_ms)
    }

    /// Byte offset in `stable` where the open line starts. Normally the end of
    /// `finalized`; if already-final text was rewritten upstream, keep cutting
    /// from the same position instead of re-emitting it or stalling.
    fn resync(&mut self, stable: &str) -> usize {
        if stable.starts_with(&self.finalized) {
            return self.finalized.len();
        }
        let mut at = self.finalized.len().min(stable.len());
        while !stable.is_char_boundary(at) {
            at -= 1;
        }
        log::warn!(
            "caption lines: stable text no longer extends the finalized prefix; resyncing at byte {at}"
        );
        self.finalized = stable[..at].to_string();
        self.open.clear();
        at
    }

    /// Finalize `open[..cut]` (dropped when it holds no words) and keep the
    /// rest open. A remainder came out of the current chunk, so it starts there.
    fn close_prefix(&mut self, cut: usize, out: &mut Vec<FinalLine>) {
        let rest = self.open.split_off(cut);
        let head = std::mem::replace(&mut self.open, rest);
        self.finalized.push_str(&head);
        let text = clean(&head);
        if has_content(text) {
            out.push(FinalLine {
                text: text.to_string(),
                start_ms: self.open_start_ms,
                end_ms: self.last_growth_ms.max(self.open_start_ms),
            });
        }
        if has_content(&self.open) {
            self.open_start_ms = self.prev_audio_ms;
        }
    }
}

fn is_terminal(c: char) -> bool {
    matches!(c, '。' | '！' | '？' | '!' | '?' | '…' | '.')
}

/// Byte offset just past the first sentence end in `text`, including repeated
/// terminals ("?!", "……") and closing quotes/brackets. A '.' counts only when
/// it ends the text or precedes whitespace and does not follow a digit, so
/// "3.5" and "3." waiting for its decimals stay open.
pub(crate) fn sentence_end(text: &str) -> Option<usize> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (k, &(i, c)) in chars.iter().enumerate() {
        if !is_terminal(c) {
            continue;
        }
        if c == '.' {
            let next_ok = chars.get(k + 1).map_or(true, |&(_, n)| n.is_whitespace());
            let prev_digit = k > 0 && chars[k - 1].1.is_ascii_digit();
            if !next_ok || prev_digit {
                continue;
            }
        }
        let mut end = i + c.len_utf8();
        for &(j, d) in &chars[k + 1..] {
            if is_terminal(d) || CLOSERS.contains(&d) {
                end = j + d.len_utf8();
            } else {
                break;
            }
        }
        return Some(end);
    }
    None
}

/// Byte offset to cut an over-long line: after the last soft break within the
/// first [`MAX_LINE_CHARS`] chars, else hard at that many chars.
fn length_cut(text: &str) -> usize {
    let mut soft = None;
    for (n, (i, c)) in text.char_indices().enumerate() {
        if n == MAX_LINE_CHARS {
            return soft.unwrap_or(i);
        }
        if n >= MIN_SOFT_CUT_CHARS && SOFT_BREAKS.contains(&c) {
            soft = Some(i + c.len_utf8());
        }
    }
    text.len()
}

/// Strip what cannot start or end a caption: surrounding whitespace and
/// leading punctuation left over from the previous cut.
fn clean(text: &str) -> &str {
    text.trim_start_matches(|c: char| {
        c.is_whitespace() || SOFT_BREAKS.contains(&c) || is_terminal(c)
    })
    .trim_end()
}

fn has_content(text: &str) -> bool {
    text.chars().any(char::is_alphanumeric)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, start_ms: u64, end_ms: u64) -> FinalLine {
        FinalLine {
            text: text.into(),
            start_ms,
            end_ms,
        }
    }

    #[test]
    fn chunks_grow_one_open_line() {
        let mut a = LineAssembler::new();
        assert!(a.update("我们", 1120).is_empty());
        assert!(a.update("我们把这个", 2240).is_empty());
        assert_eq!(a.open_line(), ("我们把这个", 0));
    }

    #[test]
    fn sentence_end_finalizes_and_keeps_the_rest_open() {
        let mut a = LineAssembler::new();
        assert!(a.update("开场", 1120).is_empty());
        assert_eq!(
            a.update("开场白。我们", 2240),
            vec![line("开场白。", 0, 2240)]
        );
        // The remainder came out of the chunk that started at 1120.
        assert_eq!(a.open_line(), ("我们", 1120));
        assert_eq!(
            a.update("开场白。我们走吧！", 3360),
            vec![line("我们走吧！", 1120, 3360)]
        );
        assert_eq!(a.open_line(), ("", 1120));
    }

    #[test]
    fn several_sentences_in_one_update() {
        let mut a = LineAssembler::new();
        assert_eq!(
            a.update("Hello there. How are you? Fine", 1120),
            vec![line("Hello there.", 0, 1120), line("How are you?", 0, 1120)]
        );
        assert_eq!(a.open_line().0, "Fine");
    }

    #[test]
    fn decimal_point_does_not_end_a_sentence() {
        assert!(LineAssembler::new()
            .update("版本 3.5 发布", 1120)
            .is_empty());
        // A trailing "3." may still be waiting for its decimals.
        assert!(LineAssembler::new().update("版本 3.", 1120).is_empty());
    }

    #[test]
    fn pause_finalizes_after_two_empty_chunks() {
        let mut a = LineAssembler::new();
        assert!(a.update("我们开会", 1120).is_empty());
        assert_eq!(a.tick(2240), None, "one empty chunk is a hesitation");
        assert_eq!(a.tick(3360), Some(line("我们开会", 0, 1120)));
        assert_eq!(a.tick(4480), None);
    }

    #[test]
    fn late_punctuation_after_a_pause_is_dropped() {
        let mut a = LineAssembler::new();
        a.update("我们开会", 1120);
        assert!(a.tick(3360).is_some());
        assert!(a.update("我们开会。", 4480).is_empty());
        assert!(a.update("我们开会。，然后", 5600).is_empty());
        assert_eq!(a.open_line(), ("然后", 4480));
    }

    #[test]
    fn long_line_cuts_at_the_last_soft_break() {
        let head = "字".repeat(30);
        let tail = "词".repeat(60);
        let text = format!("{head}，{tail}");
        let mut a = LineAssembler::new();
        assert_eq!(
            a.update(&text, 1120),
            vec![line(&format!("{head}，"), 0, 1120)]
        );
        assert_eq!(a.open_line().0, tail);
    }

    #[test]
    fn long_line_without_breaks_cuts_hard() {
        let text = "字".repeat(100);
        let mut a = LineAssembler::new();
        let finals = a.update(&text, 1120);
        assert_eq!(finals.len(), 1);
        assert_eq!(finals[0].text.chars().count(), MAX_LINE_CHARS);
        assert_eq!(a.open_line().0.chars().count(), 100 - MAX_LINE_CHARS);
    }

    #[test]
    fn finish_flushes_the_open_line() {
        let mut a = LineAssembler::new();
        a.update("我们", 1120);
        assert_eq!(a.finish("我们开会", 2000), vec![line("我们开会", 0, 2000)]);
        assert_eq!(a.open_line().0, "");
    }

    #[test]
    fn full_text_keeps_lines_flowing_where_committed_froze() {
        // Field log 2026-10-17: committed stopped at 434 B after "▁" + "▁xxx"
        // collapsed to one space in the full text; the full text kept
        // growing, so lines cut from it keep coming.
        let mut a = LineAssembler::new();
        assert!(a.update("我们", 1120).is_empty());
        assert!(a.update("我们 OK", 2240).is_empty());
        assert_eq!(
            a.update("我们 OK。下一句", 3360),
            vec![line("我们 OK。", 0, 3360)]
        );
        assert_eq!(a.open_line(), ("下一句", 2240));
    }

    #[test]
    fn rewritten_final_text_resyncs_without_duplicates() {
        let mut a = LineAssembler::new();
        assert_eq!(a.update("你好。我们", 1120).len(), 1);
        // Same byte length, different prefix: continue after it.
        assert!(a.update("您好。我们去", 2240).is_empty());
        assert_eq!(a.open_line().0, "我们去");
    }
}
