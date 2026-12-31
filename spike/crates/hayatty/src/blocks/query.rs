//! 出力の保持方法が変わっても、照合と除外の条件は同じにする。
#[derive(Default)]
pub(super) struct Query {
    pub(super) text: String,
    pub(super) case: bool,
    pub(super) exclude: bool,
}

impl Query {
    pub(super) fn extend(&mut self, text: &str) -> Option<usize> {
        let before = self.text.len();
        self.text.extend(
            text.chars()
                .filter(|c| !c.is_control())
                .take(512usize.saturating_sub(self.text.chars().count())),
        );
        (self.text.len() != before).then_some(before)
    }

    // 除外中は、いったん消えた行も追記で再び表示される。
    // 大文字小文字を無視する検索では、語末の Σ などが追記で別の小文字になる。
    pub(super) fn can_narrow(&self, before: usize) -> bool {
        let previous = &self.text[..before];
        !self.exclude
            && !previous.is_empty()
            && (self.case
                || previous.is_ascii()
                || previous.chars().all(case_invariant)
                || self
                    .text
                    .to_lowercase()
                    .starts_with(&previous.to_lowercase()))
    }

    // 履歴と画面にまたがる行は、一致したかどうかを先に覚え、行全体で除外を判定する。
    pub(super) fn matcher(&self) -> impl FnMut(&str) -> bool + '_ {
        let query = self.text.as_str();
        let literal = self.case || query.chars().all(case_invariant);
        let mut lower = (!literal).then(|| LowercaseQuery::from_query(query));
        move |line| match &mut lower {
            Some(folded) => folded.matches_line(line),
            None => line.contains(query),
        }
    }

    // 一致が確定すれば None。区間検索でも同じ文脈を残して照合を再開する。
    pub(super) fn resume_at(&self, text: &str) -> Option<usize> {
        // Σ の小文字化には前後の文脈が必要。σ・ς を探すときは、単語の途中で
        // 語末の判定を確定しない。再開位置の側にも文脈を残す。
        let sigma = !self.case && self.text.contains(['Σ', 'σ', 'ς']);
        let boundary = |ch: char| {
            ch.is_ascii_alphanumeric()
                || ch.is_ascii_whitespace()
                || matches!(ch, 'Α'..='Ρ' | 'Τ'..='Ω' | 'α'..='ω' | '一'..='鿿')
        };
        let fixed = if sigma {
            text.rfind(boundary)
                .map_or("", |i| &text[..text.ceil_char_boundary(i + 1)])
        } else {
            text
        };
        if self.text.is_empty() || self.matcher()(fixed) {
            None
        } else {
            // 小文字化で文字数が増える İ も、元の UTF-8 のバイト数以内に収まる。
            let overlap = fixed
                .char_indices()
                .rev()
                .nth(self.text.len() - 1)
                .map_or(0, |(i, _)| i);
            Some(if sigma {
                fixed[..overlap].rfind(boundary).unwrap_or(0)
            } else {
                overlap
            })
        }
    }

    pub(super) fn includes(&self, found: impl FnOnce() -> bool) -> bool {
        self.text.is_empty() || found() != self.exclude
    }

    pub(super) fn predicate(&self) -> impl FnMut(&str) -> bool + '_ {
        let mut matches = self.matcher();
        move |line| self.includes(|| matches(line))
    }
}

// 長い行では一致が確定したら None。そうでなければ境界をまたぐ照合だけを残す。
pub(super) enum PrefixSearch {
    Plain(Option<String>),
    // Σ の後ろに結合記号などが続くと語末かどうかをまだ決められない。
    // 後続の文字に大文字・小文字の区別がない場合とある場合の両方を控え、
    // 文脈の確定を待つために任意の長さの本文を持ち続けずに済むようにする。
    Sigma {
        cased: bool,
        suffixes: [Option<String>; 2],
    },
}

impl PrefixSearch {
    pub(super) fn new(query: &Query) -> Self {
        if !query.case && query.text.contains(['Σ', 'σ', 'ς']) {
            Self::Sigma {
                cased: false,
                suffixes: [Some(String::new()), Some(String::new())],
            }
        } else {
            Self::Plain((!query.text.is_empty()).then(String::new))
        }
    }

    pub(super) fn push(&mut self, query: &Query, text: &str) {
        match self {
            Self::Plain(suffix) => {
                if let Some(mut joined) = suffix.take() {
                    joined.push_str(text);
                    *suffix = query
                        .resume_at(&joined)
                        .map(|from| joined[from..].to_owned());
                }
            }
            Self::Sigma { cased, suffixes } => {
                let before = if *cased { 'a' } else { ' ' };
                *suffixes =
                    [' ', 'a'].map(|after| sigma_suffix(query, suffixes, before, text, after));
                *cased = format!("{before}{text}Σ").to_lowercase().ends_with('ς');
            }
        }
    }

    // 続きを読まなくても、検索語を含むと決まったか。
    pub(super) fn found(&self) -> bool {
        match self {
            Self::Plain(suffix) => suffix.is_none(),
            Self::Sigma { suffixes, .. } => suffixes.iter().all(Option::is_none),
        }
    }

    pub(super) fn includes(&self, query: &Query, text: &str) -> bool {
        query.includes(|| {
            self.found()
                || match self {
                    Self::Plain(suffix) => suffix.as_ref().is_some_and(|previous| {
                        let mut joined = previous.clone();
                        joined.push_str(text);
                        query.matcher()(&joined)
                    }),
                    Self::Sigma { cased, suffixes } => {
                        let before = if *cased { 'a' } else { ' ' };
                        sigma_suffix(query, suffixes, before, text, ' ').is_none()
                    }
                }
        })
    }

    #[cfg(test)]
    pub(super) fn retained_bytes(&self) -> usize {
        match self {
            Self::Plain(suffix) => suffix.as_ref().map_or(0, String::capacity),
            Self::Sigma { suffixes, .. } => suffixes.iter().flatten().map(String::capacity).sum(),
        }
    }
}

fn sigma_suffix(
    query: &Query,
    suffixes: &[Option<String>; 2],
    before: char,
    text: &str,
    after: char,
) -> Option<String> {
    // 語末判定で無視される文字の表は Rust の小文字化と共有する。
    // 先頭の Σ が σ に変わるときだけ、前の区間の「後続あり」を選ぶ。
    let follows = format!("aΣ{text}{after}").to_lowercase().starts_with("aσ");
    let mut joined = suffixes[usize::from(follows)].clone()?;
    let folded = format!("{before}{text}{after}").to_lowercase();
    joined.push_str(&folded[1..folded.len() - 1]);
    let needle = query.text.to_lowercase();
    if joined.contains(&needle) {
        return None;
    }
    let from = joined.ceil_char_boundary(joined.len().saturating_sub(needle.len() - 1));
    Some(joined[from..].to_owned())
}

// 小文字に変換しても変わらず、別の文字の小文字化でも現れない範囲に限る。
fn case_invariant(ch: char) -> bool {
    match ch {
        '\u{3040}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}' => true,
        _ => ch.is_ascii() && !ch.is_ascii_alphabetic(),
    }
}

struct LowercaseQuery {
    text: String,
    ascii: bool,
    fold_ascii_only: bool,
    scratch: String,
}

impl LowercaseQuery {
    fn from_query(query: &str) -> Self {
        let text = query.to_lowercase();
        Self {
            ascii: text.is_ascii(),
            fold_ascii_only: text.chars().all(|ch| ch.is_ascii() || case_invariant(ch)),
            text,
            scratch: String::new(),
        }
    }

    #[inline]
    fn matches_line(&mut self, line: &str) -> bool {
        let ascii = line.is_ascii();
        if ascii && !self.ascii {
            return false;
        }
        let scratch = &mut self.scratch;
        scratch.clear();
        // 非 ASCII から ASCII が生じるのは K → k と İ → i + 結合点だけ。
        if ascii || (self.fold_ascii_only && !line.contains('K') && !line.contains('İ')) {
            if let [letter] = self.text.as_bytes() {
                return line.as_bytes().contains(letter)
                    || line.as_bytes().contains(&letter.to_ascii_uppercase());
            }
            scratch.push_str(line);
            scratch.make_ascii_lowercase();
        } else if line.contains('Σ') {
            // 語末かどうかで小文字が変わる。
            return line.to_lowercase().contains(&self.text);
        } else {
            for ch in line.chars() {
                if ch.is_ascii() {
                    scratch.push(ch.to_ascii_lowercase());
                } else if case_invariant(ch) {
                    scratch.push(ch);
                } else {
                    scratch.extend(ch.to_lowercase());
                }
            }
        }
        scratch.contains(&self.text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paged_sigma_search_bounds_the_context_across_combining_marks() {
        let marks = "\u{301}".repeat(4096);
        for needle in ["οσ", "ος", "σ", "ς", "αΣ"] {
            let query = Query {
                text: needle.into(),
                ..Query::default()
            };
            let mut search = PrefixSearch::new(&query);
            for chunk in ["Ο", &marks, "Σ", &marks, &marks] {
                search.push(&query, chunk);
                assert!(search.retained_bytes() <= 2 * needle.len());
            }
            for tail in ["", " ", "α", "Σ"] {
                let whole = format!("Ο{marks}Σ{marks}{marks}{tail}");
                assert_eq!(search.includes(&query, tail), query.predicate()(&whole));
            }
        }
    }

    #[test]
    fn lowercase_shortcuts_hold_for_all_unicode_scalars() {
        // Unicode の表が更新されたときも、変換を省く範囲と例外を検証する。
        for ch in char::MIN..=char::MAX {
            let mut lower = ch.to_lowercase();
            if lower.clone().eq([ch]) {
                continue;
            }
            assert!(!case_invariant(ch), "{ch:?}");
            assert!(!lower.clone().any(case_invariant), "{ch:?}");
            if !ch.is_ascii() && lower.any(|c| c.is_ascii()) {
                assert!(matches!(ch, 'K' | 'İ'), "{ch:?}");
            }
        }
    }
}
