use std::collections::HashMap;
use std::env;
use std::fs;

/// 単語と回数の組。
struct Entry {
    word: String,
    count: usize,
}

/// 文章を、空白と句読点で単語に分ける。
fn tokenize(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    for c in text.chars() {
        if c.is_whitespace() || matches!(c, ',' | '.' | '、' | '。') {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
        } else {
            current.push(c);
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// 単語ごとの回数を数えて、多い順に並べる。
fn count(words: Vec<String>) -> Vec<Entry> {
    let mut map: HashMap<String, usize> = HashMap::new();
    for w in words {
        *map.entry(w).or_insert(0) += 1;
    }
    let mut entries: Vec<Entry> = map
        .into_iter()
        .map(|(word, count)| Entry { word, count })
        .collect();
    entries.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.word.cmp(&b.word)));
    entries
}

fn main() {
    let Some(path) = env::args().nth(1) else {
        eprintln!("使い方: wordfreq <ファイル>");
        std::process::exit(2);
    };
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("{path}: {e}");
            std::process::exit(1);
        }
    };
    for e in count(tokenize(&text)).iter().take(20) {
        println!("{:>6}  {}", e.count, e.word);
    }
}
