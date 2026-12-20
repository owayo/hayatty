//! 辞書の取得と統合はビルド時のみ。アプリ側には検索用の文字列だけを渡す。
use crate::normalize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, env, fs, path::PathBuf, time::Duration};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

struct Source {
    url: &'static str,
    sha256: &'static str,
}

const JA: Source = Source {
    url: "https://cdn.jsdelivr.net/npm/emojibase-data@18.0.0/ja/data.json",
    sha256: "8b3cdfd795e07f0175a7f9a16eeefdf5d91a20de8450104ad2e1162dc7515424",
};
const CLDR: Source = Source {
    url: "https://raw.githubusercontent.com/unicode-org/cldr-json/48.0.0/cldr-json/cldr-annotations-full/annotations/ja/annotations.json",
    sha256: "737ce4bea3d52d904f7744eb7653ea55100c99232255609a913f69a5a8c3d6c1",
};
const EN: Source = Source {
    url: "https://cdn.jsdelivr.net/npm/emojibase-data@18.0.0/en/data.json",
    sha256: "f8c561877ac08c3a33c96d1c02fd064b1dfbe24ddce8b6fd243ecb346ce96913",
};
const EMOJI_JA: Source = Source {
    url: "https://raw.githubusercontent.com/yagays/emoji-ja/37ddb3b708270fdde25a1b0f62c59f525c279cdb/data/emoji_ja.json",
    sha256: "9ecc4a9cfbe947e6d1a1799742615a2fc0d77668a5a19258d464bad7467f4656",
};
const EMOJILIB: Source = Source {
    url: "https://raw.githubusercontent.com/muan/emojilib/b4da69426d5dc6e8c8c02c09b163ff3e7160b316/dist/emoji-en-US.json",
    sha256: "7974e9162e1505aa1b02d07a04e4eefa5c51864d6c32e477121c635201e2eca2",
};
const GITHUB: Source = Source {
    url: "https://cdn.jsdelivr.net/npm/emojibase-data@18.0.0/en/shortcodes/github.json",
    sha256: "d6bb7101e7bab1e52b30f4b3562da2319b484a6266352a1119f0d1ba52db23db",
};
const NATIVE: Source = Source {
    url: "https://cdn.jsdelivr.net/npm/emojibase-data@18.0.0/ja/shortcodes/cldr-native.json",
    sha256: "09d6f4ca5d1645ade81e91ebe0acb4888b99bf6ed109f4f838d8acf17cf3e1b9",
};
const MOZC: Source = Source {
    url: "https://raw.githubusercontent.com/google/mozc/ab464869f9730206a0d79a38490f25a7bc4d727f/src/data/emoji/emoji_data.tsv",
    sha256: "cd469564e1cc4e5ec4dc4035cde38568e86da4528849ca7374c96bf628160572",
};

fn verified(bytes: &[u8], expected: &str) -> bool {
    expected.len() == 64
        && Sha256::digest(bytes)
            .iter()
            .enumerate()
            .all(|(i, &byte)| u8::from_str_radix(&expected[i * 2..i * 2 + 2], 16) == Ok(byte))
}

impl Source {
    fn load(&self, agent: &ureq::Agent) -> Vec<u8> {
        let cache = env::var_os("HAYATTY_EMOJI_CACHE")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env::var_os("CARGO_HOME").expect("Cargo home")).join("hayatty/emoji")
            });
        let path = cache.join(self.sha256);
        if let Ok(data) = fs::read(&path)
            && verified(&data, self.sha256)
        {
            return data;
        }
        let url = self.url;
        assert!(
            env::var("CARGO_NET_OFFLINE").as_deref() != Ok("true"),
            "Missing or invalid cached emoji source {url} in {}. Populate HAYATTY_EMOJI_CACHE with an online build first.",
            cache.display()
        );
        let fetch = || {
            agent
                .get(url)
                .call()?
                .into_body()
                .with_config()
                .limit(16 * 1024 * 1024)
                .read_to_vec()
        };
        let data = fetch()
            .or_else(|_| fetch())
            .unwrap_or_else(|err| panic!("Failed to fetch {url}: {err}"));
        assert!(
            verified(&data, self.sha256),
            "Emoji source failed SHA-256 check: {url}"
        );
        fs::create_dir_all(&cache).expect("create emoji cache");
        // 他のターゲットを並行ビルドしても書き込み途中のファイルを読ませない。
        let tmp = path.with_extension(std::process::id().to_string());
        fs::write(&tmp, &data).expect("write emoji cache");
        fs::rename(tmp, &path).expect("save emoji cache");
        data
    }

    fn json(&self, agent: &ureq::Agent) -> Value {
        serde_json::from_slice(&self.load(agent)).expect("invalid emoji JSON")
    }
}

pub fn plain(text: &str) -> String {
    text.replace(['\u{fe0e}', '\u{fe0f}'], "")
}

#[derive(Default)]
pub struct Terms(Vec<String>);

impl Terms {
    fn add(&mut self, term: &str) {
        let word = normalize(term.trim());
        if !word.is_empty() && !self.0.contains(&word) {
            self.0.push(word);
        }
    }
    fn append(&mut self, value: &Value) {
        match value {
            Value::Array(words) => words.iter().for_each(|w| self.append(w)),
            Value::String(word) => self.add(word),
            _ => {}
        }
    }

    pub fn write(&self, emoji: &emojis::Emoji, out: &mut String) {
        // 先頭4語は完全一致を優先する絵文字、英名、ショートコード、日本語名。
        let glyph = emoji.as_str();
        let primary = [
            plain(glyph),
            normalize(emoji.name()),
            normalize(emoji.shortcode().unwrap_or("")),
        ];
        out.push_str(glyph);
        for word in &primary {
            out.push('\t');
            out.push_str(word);
        }
        for word in &self.0 {
            if !primary.contains(word) {
                out.push('\t');
                out.push_str(word);
            }
        }
        out.push('\n');
    }
}

pub fn dictionary() -> HashMap<String, Terms> {
    println!("cargo:rerun-if-env-changed=HAYATTY_EMOJI_CACHE");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into();
    let mut words: HashMap<String, Terms> = HashMap::new();
    let annotations = CLDR.json(&agent);
    for (glyph, row) in annotations["annotations"]["annotations"]
        .as_object()
        .unwrap()
    {
        let terms = words.entry(plain(glyph)).or_default();
        terms.append(&row["tts"]);
        terms.append(&row["default"]);
    }
    let github = GITHUB.json(&agent);
    let native = NATIVE.json(&agent);
    for source in [JA, EN] {
        let labels = source.json(&agent);
        for row in labels.as_array().unwrap() {
            let glyph = row["emoji"].as_str().unwrap();
            let code = row["hexcode"].as_str().unwrap();
            let terms = words.entry(plain(glyph)).or_default();
            for value in [
                &row["label"],
                &row["tags"],
                &row["emoticon"],
                &github[code],
                &native[code],
            ] {
                terms.append(value);
            }
        }
    }
    for (glyph, row) in EMOJI_JA.json(&agent).as_object().unwrap() {
        let terms = words.entry(plain(glyph)).or_default();
        terms.append(&row["short_name"]);
        terms.append(&row["keywords"]);
    }
    for (glyph, row) in EMOJILIB.json(&agent).as_object().unwrap() {
        words.entry(plain(glyph)).or_default().append(row);
    }
    let data = MOZC.load(&agent);
    for line in std::str::from_utf8(&data)
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#'))
    {
        let mut fields = line.split('\t');
        if let (Some(glyph), Some(kana), Some(tags)) = (fields.nth(1), fields.next(), fields.nth(2))
        {
            let terms = words.entry(plain(glyph)).or_default();
            for word in kana.split_whitespace().chain(tags.split_whitespace()) {
                terms.add(word);
            }
        }
    }
    words
}
