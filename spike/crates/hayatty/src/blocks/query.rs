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

    pub(super) fn includes(&self, found: impl FnOnce() -> bool) -> bool {
        self.text.is_empty() || found() != self.exclude
    }

    pub(super) fn predicate(&self) -> impl FnMut(&str) -> bool + '_ {
        let mut matches = self.matcher();
        move |line| self.includes(|| matches(line))
    }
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
