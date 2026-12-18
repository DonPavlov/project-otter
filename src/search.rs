//! Forgiving text search shared by both stores: case, umlauts ("ä", "ae", "a"), accents,
//! word order and camel case do not matter.

/// Lower case, German umlauts spelled out (as in catalog file names), accents dropped,
/// camel case split ("WissenQuizzen" -> "wissen quizzen"), other marks to spaces.
pub fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut prev: Option<char> = None;
    for ch in text.chars() {
        if let Some(p) = prev
            && ((ch.is_uppercase() && p.is_lowercase())
                || (ch.is_ascii_digit() && p.is_alphabetic())
                || (ch.is_alphabetic() && p.is_ascii_digit()))
        {
            out.push(' ');
        }
        prev = Some(ch);
        for c in ch.to_lowercase() {
            match c {
                'ä' => out.push_str("ae"),
                'ö' => out.push_str("oe"),
                'ü' => out.push_str("ue"),
                'ß' => out.push_str("ss"),
                'à' | 'á' | 'â' => out.push('a'),
                'è' | 'é' | 'ê' | 'ë' => out.push('e'),
                'ì' | 'í' | 'î' | 'ï' => out.push('i'),
                'ò' | 'ó' | 'ô' => out.push('o'),
                'ù' | 'ú' | 'û' => out.push('u'),
                'ç' => out.push('c'),
                'ñ' => out.push('n'),
                c if c.is_alphanumeric() => out.push(c),
                _ => out.push(' '),
            }
        }
    }
    out
}

/// `fold`, then "ae"/"oe"/"ue" as plain vowels, so "Märchen", "Maerchen" and "Marchen" meet.
pub fn loose(text: &str) -> String {
    fold(text).replace("ae", "a").replace("oe", "o").replace("ue", "u")
}

/// Every word of `query` occurs in `haystack` (also with the haystack's words run together).
pub fn matches(query: &str, haystack: &str) -> bool {
    let q = loose(query);
    let h = loose(haystack);
    let compact: String = h.split_whitespace().collect();
    q.split_whitespace().all(|w| h.contains(w) || compact.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn umlauts_case_order_and_camel_case() {
        for q in ["märchen", "maerchen", "Marchen", "MÄRCHEN"] {
            assert!(matches(q, "Meine_schoensten_Maerchen"), "{q}");
            assert!(matches(q, "Meine schönsten Märchen"), "{q}");
        }
        assert!(matches("tiere bilderlexikon", "Bilderlexikon Tiere"));
        assert!(matches("quizzen dino", "WissenQuizzenDinosaurier"));
        assert!(matches("wissenquizzen", "Wissen Quizzen"));
        assert!(matches("strasse", "Straßenverkehr"));
        assert!(matches("", "anything"));
        assert!(!matches("bauernhof zoo", "WWW Bauernhof"));
    }
}
