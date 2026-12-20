// Shared by the build-time dictionary and the runtime search field.
fn normalize(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for ch in text.chars() {
        let ch = match ch {
            '\u{fe0e}' | '\u{fe0f}' => continue,
            'ァ'..='ヶ' => char::from_u32(ch as u32 - 0x60).unwrap(),
            '！'..='～' => char::from_u32(ch as u32 - 0xfee0).unwrap(),
            _ => ch,
        };
        if ch == '_' || ch.is_whitespace() {
            if !result.is_empty() && !result.ends_with(' ') {
                result.push(' ');
            }
        } else {
            result.push(ch.to_ascii_lowercase());
        }
    }
    if result.ends_with(' ') {
        result.pop();
    }
    result
}
