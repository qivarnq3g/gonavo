const MAX_DP_NEEDLE: usize = 32;
const MAX_DP_HAY: usize = 128;

pub fn is_subsequence(needle: &[u8], hay: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > hay.len() {
        return false;
    }
    let mut at = 0;
    for &byte in needle {
        let Some(offset) = memchr::memchr(byte, &hay[at..]) else {
            return false;
        };
        at += offset + 1;
    }
    true
}

fn is_boundary_byte(byte: u8) -> bool {
    matches!(byte, b' ' | b'-' | b'_' | b'.' | b'/' | b'\\' | b'(' | b'[')
}

fn is_boundary_char(ch: char) -> bool {
    matches!(ch, ' ' | '-' | '_' | '.' | '/' | '\\' | '(' | '[')
}

fn byte_bonus(hay: &[u8], index: usize) -> i32 {
    if index == 0 {
        24
    } else if is_boundary_byte(hay[index - 1]) {
        18
    } else {
        0
    }
}

fn char_bonus(hay: &[char], index: usize) -> i32 {
    if index == 0 {
        24
    } else if is_boundary_char(hay[index - 1]) {
        18
    } else {
        0
    }
}

pub fn score(needle: &[u8], hay: &[u8]) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    if !is_subsequence(needle, hay) {
        return None;
    }
    let raw = if needle.len() <= MAX_DP_NEEDLE && hay.len() <= MAX_DP_HAY {
        score_dp(needle, hay)
    } else {
        score_greedy(needle, hay)
    };
    let min_raw = (needle.len() as i32) * 14;
    if needle.len() >= 3 && raw < min_raw {
        return None;
    }
    Some(raw - (hay.len() as i32) / 4)
}

fn score_dp(needle: &[u8], hay: &[u8]) -> i32 {
    const NEG: i32 = i32::MIN / 4;
    let m = needle.len();
    let n = hay.len();
    let mut prev_match = [NEG; MAX_DP_HAY];
    let mut prev_best = [NEG; MAX_DP_HAY];
    let mut curr_match = [NEG; MAX_DP_HAY];
    let mut curr_best = [NEG; MAX_DP_HAY];

    for j in 0..n {
        if hay[j] == needle[0] {
            prev_match[j] = 16 + byte_bonus(hay, j) - (j as i32).min(12);
        }
        prev_best[j] = if j == 0 {
            prev_match[0]
        } else {
            prev_best[j - 1].max(prev_match[j])
        };
    }

    for i in 1..m {
        let want = needle[i];
        let mut best_gap = NEG;
        for j in 0..n {
            curr_match[j] = NEG;
            if j > 0 {
                let start_gap = if prev_match[j - 1] > NEG / 2 {
                    prev_match[j - 1] - 3
                } else {
                    NEG
                };
                let extend_gap = if best_gap > NEG / 2 {
                    best_gap - 1
                } else {
                    NEG
                };
                best_gap = start_gap.max(extend_gap);
            }
            if j >= i && hay[j] == want {
                let consec = if prev_match[j - 1] > NEG / 2 {
                    prev_match[j - 1] + 12
                } else {
                    NEG
                };
                let prior = consec.max(best_gap);
                if prior > NEG / 2 {
                    curr_match[j] = prior + 16 + byte_bonus(hay, j);
                }
            }
            curr_best[j] = if j == 0 {
                curr_match[0]
            } else {
                curr_best[j - 1].max(curr_match[j])
            };
        }
        prev_match[..n].copy_from_slice(&curr_match[..n]);
        prev_best[..n].copy_from_slice(&curr_best[..n]);
    }
    prev_best[n - 1]
}

fn score_greedy(needle: &[u8], hay: &[u8]) -> i32 {
    let mut at = 0;
    let mut prev: Option<usize> = None;
    let mut total = 0;
    for &byte in needle {
        let Some(offset) = memchr::memchr(byte, &hay[at..]) else {
            return i32::MIN / 4;
        };
        let pos = at + offset;
        total += 16 + byte_bonus(hay, pos);
        if let Some(p) = prev {
            if pos == p + 1 {
                total += 12;
            } else {
                total -= 3 + (pos - p - 1).min(20) as i32;
            }
        }
        prev = Some(pos);
        at = pos + 1;
    }
    total
}

pub fn score_tokens(tokens: &[&[u8]], hay: &[u8]) -> Option<i32> {
    if tokens.is_empty() {
        return None;
    }
    let mut total = 0i32;
    for &token in tokens {
        total = total.saturating_add(score(token, hay)?);
    }
    Some(total)
}

pub fn match_positions(needle: &[char], hay: &[char]) -> Option<Vec<usize>> {
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    if let Some(start) = hay
        .windows(needle.len())
        .position(|window| window == needle)
    {
        return Some((start..start + needle.len()).collect());
    }
    let mut check = 0;
    for &ch in needle {
        let pos = hay[check..].iter().position(|&c| c == ch)?;
        check += pos + 1;
    }
    let m = needle.len();
    let n = hay.len();
    if m > MAX_DP_NEEDLE || n > MAX_DP_HAY {
        let mut out = Vec::with_capacity(m);
        let mut at = 0;
        for &ch in needle {
            let pos = hay[at..].iter().position(|&c| c == ch)?;
            out.push(at + pos);
            at += pos + 1;
        }
        return Some(out);
    }
    const NEG: i32 = i32::MIN / 4;
    let mut match_score = vec![vec![NEG; n]; m];
    let mut back = vec![vec![0usize; n]; m];

    for j in 0..n {
        if hay[j] == needle[0] {
            match_score[0][j] = 16 + char_bonus(hay, j) - (j as i32).min(12);
        }
    }

    for i in 1..m {
        let want = needle[i];
        let mut best_gap = NEG;
        let mut best_gap_pos = 0usize;
        for j in 0..n {
            if j > 0 {
                let start_gap = if match_score[i - 1][j - 1] > NEG / 2 {
                    match_score[i - 1][j - 1] - 3
                } else {
                    NEG
                };
                let extend_gap = if best_gap > NEG / 2 {
                    best_gap - 1
                } else {
                    NEG
                };
                if start_gap >= extend_gap {
                    best_gap = start_gap;
                    best_gap_pos = j - 1;
                } else {
                    best_gap = extend_gap;
                }
            }
            if j >= i && hay[j] == want {
                let consec = if match_score[i - 1][j - 1] > NEG / 2 {
                    match_score[i - 1][j - 1] + 12
                } else {
                    NEG
                };
                if consec >= best_gap && consec > NEG / 2 {
                    match_score[i][j] = consec + 16 + char_bonus(hay, j);
                    back[i][j] = j - 1;
                } else if best_gap > NEG / 2 {
                    match_score[i][j] = best_gap + 16 + char_bonus(hay, j);
                    back[i][j] = best_gap_pos;
                }
            }
        }
    }

    let (mut best_j, mut best_val) = (0, NEG);
    for j in 0..n {
        if match_score[m - 1][j] > best_val {
            best_val = match_score[m - 1][j];
            best_j = j;
        }
    }
    if best_val <= NEG / 2 {
        return None;
    }
    let mut positions = vec![0usize; m];
    let mut cur = best_j;
    for i in (0..m).rev() {
        positions[i] = cur;
        if i > 0 {
            cur = back[i][cur];
        }
    }
    Some(positions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_word_boundaries_and_consecutive_matches() {
        let exact = score(b"mtexe", b"my-tool.exe").unwrap();
        let noisy = score(b"mtexe", b"x_m_something_t_else_x_end.txt").unwrap();
        assert!(exact > noisy);

        let vsc = score(b"vsc", b"visual studio code").unwrap();
        let scattered = score(b"vsc", b"archive_system_cache").unwrap();
        assert!(vsc > scattered);
    }

    #[test]
    fn rejects_missing_or_out_of_order_characters() {
        assert!(score(b"xyz", b"xzy").is_none());
        assert!(!is_subsequence(b"abcd", b"abc"));
    }

    #[test]
    fn highlights_optimal_boundary_positions() {
        let needle: Vec<char> = "vsc".chars().collect();
        let hay: Vec<char> = "visual studio code".chars().collect();
        assert_eq!(match_positions(&needle, &hay), Some(vec![0, 7, 14]));

        let contiguous_needle: Vec<char> = "code".chars().collect();
        assert_eq!(
            match_positions(&contiguous_needle, &hay),
            Some(vec![14, 15, 16, 17])
        );
    }
}
