/// 最後に使った順に並べ、上限を超えたら、いちばん長く使っていないものから捨てる。
pub(crate) struct Recent<T>(Vec<T>);

impl<T> Default for Recent<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> Recent<T> {
    pub(crate) fn find(&mut self, same: impl FnMut(&T) -> bool) -> Option<&T> {
        let used = self.0.iter().rposition(same)?;
        self.0[used..].rotate_left(1);
        self.0.last()
    }

    pub(crate) fn push(&mut self, item: T, limit: usize) {
        let extra = (self.0.len() + 1).saturating_sub(limit);
        self.0.drain(..extra);
        self.0.push(item);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_least_recently_used_item_goes_first_and_a_lower_limit_shrinks_the_list() {
        let mut recent = Recent::default();
        for i in 0..4 {
            recent.push(i, 4);
        }
        assert_eq!(recent.find(|&i| i == 0), Some(&0));
        assert_eq!(recent.find(|&i| i == 9), None);
        recent.push(4, 4);
        assert_eq!(recent.0, [2, 3, 0, 4]);
        recent.push(5, 2);
        assert_eq!(recent.0, [4, 5]);
    }
}
