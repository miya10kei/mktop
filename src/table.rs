/// 並び替えや更新で行が動いても、同じ項目を選び続けるための選択状態。
#[derive(Debug)]
pub struct Selection<K> {
    key: Option<K>,
    index: usize,
}

impl<K> Default for Selection<K> {
    fn default() -> Self {
        Self {
            key: None,
            index: 0,
        }
    }
}

impl<K: Clone + PartialEq> Selection<K> {
    pub fn index(&self) -> usize {
        self.index
    }

    pub fn pin(&mut self, key: K) {
        self.key = Some(key);
    }

    /// 先頭を選んでいる間は項目を追わず、常に先頭の行を選ぶ。
    pub fn sync(&mut self, keys: &[K]) {
        let Some(key) = &self.key else {
            self.index = 0;
            return;
        };
        match keys.iter().position(|k| k == key) {
            Some(index) => self.index = index,
            None => self.select(self.index, keys),
        }
    }

    pub fn select(&mut self, index: usize, keys: &[K]) {
        self.index = index.min(keys.len().saturating_sub(1));
        self.key = match self.index {
            0 => None,
            index => keys.get(index).cloned(),
        };
    }

    pub fn move_by(&mut self, delta: isize, keys: &[K]) {
        self.select(self.index.saturating_add_signed(delta), keys);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_follows_the_item_when_rows_move() {
        let mut selection = Selection::default();
        selection.move_by(1, &["a", "b", "c"]);
        selection.sync(&["c", "a", "b"]);
        assert_eq!(selection.index(), 2);
    }

    #[test]
    fn top_row_stays_selected_when_rows_move() {
        let mut selection = Selection::default();
        selection.sync(&["a", "b"]);
        selection.sync(&["b", "a"]);
        assert_eq!(selection.index(), 0);
    }

    #[test]
    fn selection_moves_to_a_neighbor_when_the_item_disappears() {
        let mut selection = Selection::default();
        selection.move_by(2, &["a", "b", "c"]);
        selection.sync(&["a", "b"]);
        assert_eq!(selection.index(), 1);
        selection.sync(&[]);
        assert_eq!(selection.index(), 0);
    }
}
