//! A small bidirectional reorder for Hebrew and Arabic text. egui and the magnet renderer
//! draw characters left to right, so a line that is stored in reading order has to be turned
//! into the order it is seen in. Numbers and Latin words keep their own direction.
//! This is the simple version of the Unicode algorithm: enough for names, dates and short
//! texts on a magnet, not for long mixed paragraphs.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dir {
    Rtl,
    Ltr,
    Neutral,
}

fn is_rtl_char(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x05FF | 0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x200F)
}

fn is_digit(c: char) -> bool {
    c.is_ascii_digit() || matches!(c as u32, 0x0660..=0x0669 | 0x06F0..=0x06F9)
}

fn class(c: char) -> Dir {
    if is_rtl_char(c) {
        Dir::Rtl
    } else if is_digit(c) || c.is_alphabetic() {
        Dir::Ltr
    } else {
        Dir::Neutral
    }
}

/// The text has Hebrew or Arabic letters.
pub fn has_rtl(s: &str) -> bool {
    s.chars().any(is_rtl_char)
}

/// The first letter that has a direction is a right-to-left one (numbers do not count).
pub fn is_rtl(s: &str) -> bool {
    for c in s.chars() {
        if is_rtl_char(c) {
            return true;
        }
        if c.is_alphabetic() {
            return false;
        }
    }
    false
}

fn mirror(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        _ => c,
    }
}

/// The line as it is seen from left to right. Text without right-to-left letters is returned
/// unchanged.
pub fn visual(s: &str) -> String {
    if !has_rtl(s) {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let base = if is_rtl(s) { Dir::Rtl } else { Dir::Ltr };
    let mut dir: Vec<Dir> = chars.iter().map(|c| class(*c)).collect();
    // Neutrals (spaces, punctuation) follow their neighbours when both agree, else the base.
    let n = dir.len();
    let mut i = 0;
    while i < n {
        if dir[i] != Dir::Neutral {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < n && dir[j] == Dir::Neutral {
            j += 1;
        }
        let left = if i == 0 { base } else { dir[i - 1] };
        let right = if j == n { base } else { dir[j] };
        let d = if left == right { left } else { base };
        // A separator inside a number ("12.5", "10:30") stays with the number.
        let numeric_sep = j - i == 1 && i > 0 && j < n && is_digit(chars[i - 1]) && is_digit(chars[j]) && ".,:/-".contains(chars[i]);
        let d = if numeric_sep { Dir::Ltr } else { d };
        for k in dir.iter_mut().take(j).skip(i) {
            *k = d;
        }
        i = j;
    }
    // Runs of one direction.
    let mut runs: Vec<(Dir, Vec<char>)> = Vec::new();
    for (c, d) in chars.iter().zip(&dir) {
        match runs.last_mut() {
            Some((rd, v)) if rd == d => v.push(*c),
            _ => runs.push((*d, vec![*c])),
        }
    }
    let mut out = String::with_capacity(s.len());
    let mut push = |(d, v): &(Dir, Vec<char>)| {
        if *d == Dir::Rtl {
            out.extend(v.iter().rev().map(|c| mirror(*c)));
        } else {
            out.extend(v.iter());
        }
    };
    if base == Dir::Rtl {
        runs.iter().rev().for_each(&mut push);
    } else {
        runs.iter().for_each(&mut push);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latin_text_is_unchanged() {
        assert_eq!(visual("Anna and Tom 2026"), "Anna and Tom 2026");
        assert!(!is_rtl("Anna"));
    }

    #[test]
    fn hebrew_is_reversed_and_numbers_keep_their_order() {
        assert!(is_rtl("שלום"));
        assert_eq!(visual("שלום"), "םולש");
        // Hebrew, a number, Hebrew: the number stays readable and sits between the words.
        assert_eq!(visual("שלום 123 עולם"), "םלוע 123 םולש");
        // A Latin word inside Hebrew text keeps its letters in order.
        assert_eq!(visual("בר מצווה Dan"), "Dan הווצמ רב");
    }

    #[test]
    fn dates_and_brackets() {
        assert_eq!(visual("27.10.26 אבג"), "גבא 27.10.26");
        assert_eq!(visual("(אב)"), "(בא)");
    }
}
