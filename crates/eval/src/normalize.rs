//! Нормализация текста для WER: одинаковая для эталона и расшифровки.
//!
//! Регистр, пунктуация, дефисы → пробел; все апострофы (`ʻ ʼ ‘ ’ ´ \``) → `'`; `ё` → `е`. Узбекский сравнивается в
//! латинице: кириллица с обеих сторон переводится по правилам 1995 г. (`ш` → `sh`, `ў` → `o'`, …), так что расшифровку
//! `uz-Cyrl` можно сравнить с латинским эталоном и наоборот. Это оценка: правила `е` / `ye` и `ц` / `ts` однозначны не
//! для всех слов, и ошибка письменности в таких словах не видна.

/// Слова текста после нормализации. `uz` — переводить узбекскую кириллицу в латиницу.
pub fn words(text: &str, uz: bool) -> Vec<String> {
    let lower = text.to_lowercase();
    let t = if uz { uz_cyr_to_lat(&lower) } else { lower };
    let mut s = String::with_capacity(t.len());
    for c in t.chars() {
        match c {
            'ʻ' | 'ʼ' | '‘' | '’' | '´' | '`' | '\'' => s.push('\''),
            'ё' => s.push('е'),
            c if c.is_alphanumeric() => s.push(c),
            _ => s.push(' '),
        }
    }
    s.split_whitespace().map(|w| w.trim_matches('\'')).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

fn is_cyr_vowel(c: char) -> bool {
    matches!(c, 'а' | 'е' | 'ё' | 'и' | 'о' | 'у' | 'э' | 'ю' | 'я' | 'ў')
}

/// Узбекская кириллица (в нижнем регистре) → латиница с `'` вместо `ʻ` / `ʼ`.
pub fn uz_cyr_to_lat(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let mut prev: Option<char> = None;
    for c in s.chars() {
        let word_start = !prev.is_some_and(|p| p.is_alphabetic() || p == 'ъ' || p == 'ь');
        let after_vowel = prev.is_some_and(|p| is_cyr_vowel(p) || p == 'ъ' || p == 'ь');
        let r: &str = match c {
            'а' => "a",
            'б' => "b",
            'в' => "v",
            'г' => "g",
            'д' => "d",
            'е' if word_start || after_vowel => "ye",
            'е' => "e",
            'ё' => "yo",
            'ж' => "j",
            'з' => "z",
            'и' => "i",
            'й' => "y",
            'к' => "k",
            'л' => "l",
            'м' => "m",
            'н' => "n",
            'о' => "o",
            'п' => "p",
            'р' => "r",
            'с' => "s",
            'т' => "t",
            'у' => "u",
            'ф' => "f",
            'х' => "x",
            'ц' if !word_start && after_vowel => "ts",
            'ц' => "s",
            'ч' => "ch",
            'ш' => "sh",
            'щ' => "sh",
            'ъ' => "'",
            'ь' | 'ы' => "",
            'э' => "e",
            'ю' => "yu",
            'я' => "ya",
            'ў' => "o'",
            'қ' => "q",
            'ғ' => "g'",
            'ҳ' => "h",
            _ => {
                out.push(c);
                prev = Some(c);
                continue;
            }
        };
        out.push_str(r);
        prev = Some(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn punctuation_case_apostrophes() {
        assert_eq!(words("Siz, shuningdek, oʻzingiz — e’lon!", true), ["siz", "shuningdek", "o'zingiz", "e'lon"]);
        assert_eq!(words("Из-за ЁЛКИ: «да».", false), ["из", "за", "елки", "да"]);
        assert_eq!(words("25 to 30 year's", false), ["25", "to", "30", "year's"]);
        assert_eq!(words("  'quoted'  ", false), ["quoted"]);
    }

    #[test]
    fn uzbek_cyrillic_matches_latin() {
        let lat = "Internet o'zida ommaviy hamda shaxslararo aloqa elementlarini mujassamlashtiradi.";
        let cyr = "Интернет ўзида оммавий ҳамда шахслараро алоқа элементларини мужассамлаштиради.";
        assert_eq!(words(cyr, true), words(lat, true));
        assert_eq!(uz_cyr_to_lat("ер ва еди, поезд"), "yer va yedi, poyezd");
        assert_eq!(uz_cyr_to_lat("ғоз, қўй, ҳаёт, маъно, концерт"), "g'oz, qo'y, hayot, ma'no, konsert");
        assert_eq!(uz_cyr_to_lat("лицей"), "litsey");
        // без флага uz кириллица остаётся
        assert_eq!(words("Привет", false), ["привет"]);
    }
}
