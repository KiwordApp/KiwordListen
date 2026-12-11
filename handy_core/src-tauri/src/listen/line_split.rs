use super::voice::window::LinePiece;

/// Split at visible-character boundaries, keeping punctuation with its clause.
/// If the text has fewer visible characters than pieces, only real fragments
/// are returned. Empty text has no fragments.
pub(crate) fn split_line_text(
    text: &str,
    line_start_ms: u64,
    line_end_ms: u64,
    pieces: &[LinePiece],
) -> Vec<String> {
    let chars: Vec<_> = text.char_indices().filter(|(_, ch)| !ch.is_whitespace()).collect();
    let count = chars.len();
    let limit = pieces.len().min(count);
    if limit == 0 {
        return Vec::new();
    }
    let duration = |p: &LinePiece| {
        p.end_ms.min(line_end_ms).saturating_sub(p.start_ms.max(line_start_ms)) as u128
    };
    let total: u128 = pieces.iter().map(duration).sum();
    let mut elapsed = 0;
    let mut result = Vec::with_capacity(limit);
    let mut previous = 0;
    let mut start_byte = 0;
    for (i, piece) in pieces.iter().take(limit - 1).enumerate() {
        elapsed += duration(piece);
        let target = if total > 0 {
            ((count as u128 * elapsed + total / 2) / total) as usize
        } else {
            count * (i + 1) / limit
        };
        let lo = previous + 1;
        let hi = count - (limit - i - 1);
        let punctuation = (lo..=hi).filter(|&cut| {
            "，。！？；、,.!?;".contains(chars[cut - 1].1)
                && cut.abs_diff(target) <= count * 15 / 100
        }).min_by_key(|cut| cut.abs_diff(target));
        let cut = punctuation.or_else(|| {
            (lo..=hi).filter(|&cut| {
                let (byte, ch) = chars[cut - 1];
                byte + ch.len_utf8() < chars[cut].0
            }).min_by_key(|cut| cut.abs_diff(target))
        }).unwrap_or_else(|| target.clamp(lo, hi));
        let next_byte = chars[cut].0;
        result.push(text[start_byte..next_byte].trim().to_owned());
        previous = cut;
        start_byte = next_byte;
    }
    result.push(text[start_byte..].trim().to_owned());
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(text: &str, ends: &[u64]) -> Vec<String> {
        let mut start = 500;
        let pieces: Vec<_> = ends.iter().map(|&end| {
            let piece = LinePiece { start_ms: start, end_ms: 500 + end,
                cluster_key: String::new(), display_index: 1, confidence: 1.0 };
            start = piece.end_ms;
            piece
        }).collect();
        split_line_text(text, 500, start, &pieces)
    }

    #[test]
    fn chinese_clause_cuts_keep_punctuation_and_reconstruct_text() {
        let text = "先看数据，然后讨论。明天再定！";
        let parts = split(text, &[4, 10, 15]);
        assert_eq!(parts, ["先看数据，", "然后讨论。", "明天再定！"]);
        assert_eq!(parts.concat(), text);
    }

    #[test]
    fn english_prefers_a_clause_then_nearest_word_boundary() {
        assert_eq!(split(" We agree,  please continue. ", &[8, 20]), ["We agree,", "please continue."]);
        assert_eq!(split("one two three", &[5, 10]), ["one two", "three"]);
    }

    #[test]
    fn exact_unicode_cuts_reserve_characters_for_remaining_pieces() {
        assert_eq!(split("甲乙丙丁戊", &[1, 3, 5]), ["甲", "乙丙", "丁戊"]);
        assert_eq!(split("甲😊乙", &[98, 99, 100]), ["甲", "😊", "乙"]);
        assert_eq!(split("甲", &[1, 2]), ["甲"]);
        assert!(split("  ", &[1]).is_empty());
    }
}
