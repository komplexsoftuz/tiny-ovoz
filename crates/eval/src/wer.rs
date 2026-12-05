//! Расстояние Левенштейна: ошибки по словам (WER) и по символам (CER).

/// Минимум замен, вставок и удалений, чтобы из `hyp` получить `r`.
pub fn edits<T: PartialEq>(r: &[T], hyp: &[T]) -> usize {
    let mut row: Vec<usize> = (0..=hyp.len()).collect();
    for (i, x) in r.iter().enumerate() {
        let mut diag = row[0];
        row[0] = i + 1;
        for (j, y) in hyp.iter().enumerate() {
            let next = (row[j + 1] + 1).min(row[j] + 1).min(diag + usize::from(x != y));
            diag = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[hyp.len()]
}

/// Ошибки и длина эталона: по словам и по символам (слова через один пробел).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Counts {
    pub word_errors: usize,
    pub words: usize,
    pub char_errors: usize,
    pub chars: usize,
}

impl Counts {
    pub fn of(r: &[String], hyp: &[String]) -> Counts {
        let (rc, hc): (Vec<char>, Vec<char>) = (r.join(" ").chars().collect(), hyp.join(" ").chars().collect());
        Counts { word_errors: edits(r, hyp), words: r.len(), char_errors: edits(&rc, &hc), chars: rc.len() }
    }

    pub fn add(&mut self, o: Counts) {
        self.word_errors += o.word_errors;
        self.words += o.words;
        self.char_errors += o.char_errors;
        self.chars += o.chars;
    }

    /// WER, %.
    pub fn wer(&self) -> f64 {
        100.0 * self.word_errors as f64 / self.words.max(1) as f64
    }

    /// CER, %.
    pub fn cer(&self) -> f64 {
        100.0 * self.char_errors as f64 / self.chars.max(1) as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn edit_distance() {
        assert_eq!(edits(&w("a b c"), &w("a b c")), 0);
        assert_eq!(edits(&w("a b c"), &w("a x c")), 1); // замена
        assert_eq!(edits(&w("a b c"), &w("a c")), 1); // удаление
        assert_eq!(edits(&w("a b c"), &w("a b c d")), 1); // вставка
        assert_eq!(edits(&w("a b c"), &w("")), 3);
        assert_eq!(edits(&w(""), &w("a b")), 2);
        assert_eq!(edits(&"kitten".chars().collect::<Vec<_>>(), &"sitting".chars().collect::<Vec<_>>()), 3);
    }

    #[test]
    fn rates() {
        let mut c = Counts::of(&w("the cat sat"), &w("the cat sit"));
        assert_eq!((c.word_errors, c.words, c.char_errors, c.chars), (1, 3, 1, 11));
        c.add(Counts::of(&w("a b"), &w("a b")));
        assert!((c.wer() - 20.0).abs() < 1e-9);
    }
}
