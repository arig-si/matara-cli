//! Text from Matara or a Floor is untrusted: it is printed only through `printable`.

/// `s` with every control character but newline and tab replaced by U+FFFD, so it cannot move the cursor,
/// recolour the terminal or overwrite what was printed before it.
pub fn printable(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() && c != '\n' && c != '\t' {
                '\u{fffd}'
            } else {
                c
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_text_and_drops_controls() {
        assert_eq!(printable("a\tb\nc é"), "a\tb\nc é");
        assert_eq!(
            printable("\u{1b}[2Jok\r\u{7}\u{9b}31m\u{0}"),
            "\u{fffd}[2Jok\u{fffd}\u{fffd}\u{fffd}31m\u{fffd}"
        );
    }
}
