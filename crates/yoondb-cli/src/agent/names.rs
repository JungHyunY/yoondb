//! 질문이 부르는 프로젝트를 찾는다. 폴더 이름, 소개 항목의 제목, 별명 태그와 비교한다.
//! 영어 이름을 한글로 적은 경우("싱크링크")는 두 글자의 소리에서 자음만 남겨 비교한다. 외부 모델은 쓰지 않는다.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use super::injection::{Node, GLOBAL_PROJECT};

/// 사용자가 프로젝트를 부르는 이름. 예: `alias:파란 새`
pub const ALIAS_TAG: &str = "alias:";
/// 자음이 이보다 적으면 다른 말과 우연히 같아지기 쉽다. 폴더 이름의 한 부분("dungeon")은 더 길어야 한다("단기간").
const MIN_SOUNDS: usize = 4;
const MIN_PART_SOUNDS: usize = 5;
const MIN_NAME: usize = 3;
/// 한 단어가 이보다 많은 프로젝트에 맞으면 어느 것도 가리키지 않는다고 본다.
const MAX_SHARED: usize = 2;
const MAX_NAMED: usize = 2;

pub fn is_overview(node: &Node) -> bool {
    node.id.ends_with("-overview") && node.project != GLOBAL_PROJECT
}

fn is_hangul(c: char) -> bool {
    ('가'..='힣').contains(&c)
}

/// 글자와 숫자가 이어진 덩어리. 한글과 영문이 붙어 있으면("윤db에") 한 덩어리다.
fn chunks(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|chunk| !chunk.is_empty())
}

pub(super) fn squeeze(text: &str) -> String {
    chunks(text).collect::<String>().to_lowercase()
}

/// 소리에서 자음만 남긴 뼈대. "싱크링크"와 "synclink"는 둘 다 SNKLNK가 된다.
fn sounds(word: &str) -> String {
    let word: Vec<char> = word.to_lowercase().chars().collect();
    let mut out = String::new();
    let mut push = |sound: &str| {
        for c in sound.chars() {
            if !out.ends_with(c) {
                out.push(c);
            }
        }
    };
    for (i, &c) in word.iter().enumerate() {
        if is_hangul(c) {
            let code = c as usize - '가' as usize;
            let (first, vowel, last) = (code / 588, code % 588 / 28, code % 28);
            const FIRST: [&str; 19] =
                ["K", "K", "N", "T", "T", "L", "M", "P", "P", "S", "S", "", "J", "J", "J", "K", "T", "P", "H"];
            const LAST: [&str; 28] = [
                "", "K", "K", "K", "N", "N", "N", "T", "L", "K", "M", "P", "L", "T", "P", "L", "M", "P", "P", "T", "T",
                "N", "T", "T", "K", "T", "P", "T",
            ];
            // ㅑ ㅒ ㅕ ㅖ ㅛ ㅠ 앞의 ㅇ은 영어의 y 소리다.
            let glide = first == 11 && [2, 3, 6, 7, 12, 17].contains(&vowel);
            push(if glide { "Y" } else { FIRST[first] });
            push(LAST[last]);
            continue;
        }
        let next = word.get(i + 1).copied().unwrap_or(' ');
        let is_vowel = |c: char| "aeiouy".contains(c);
        push(match c {
            'b' | 'f' | 'p' | 'v' => "P",
            'c' if "eiy".contains(next) => "S",
            'c' if next == 'h' => "J",
            'c' | 'g' | 'k' | 'q' => "K",
            'd' | 't' => "T",
            'h' if i == 0 => "H",
            'j' | 'z' => "J",
            'l' => "L",
            'r' if is_vowel(next) => "L",
            'm' => "M",
            'n' => "N",
            's' => "S",
            'x' => "KS",
            'y' if is_vowel(next) => "Y",
            _ => "",
        });
    }
    out
}

/// 한글이 든 덩어리가 이 영어 이름을 소리 나는 대로 적은 말로 시작하는가. 뒤에는 조사가 붙을 수 있다.
pub(super) fn is_spoken(name: &str, chunk: &str) -> bool {
    let chars: Vec<char> = chunk.chars().collect();
    let sound = sounds(name);
    sound.len() >= MIN_SOUNDS
        && chars.first().copied().is_some_and(|first| is_hangul(first) && fits_first_vowel(name, first))
        && (syllables(name)..=chars.len()).any(|end| sounds(&chars[..end].iter().collect::<String>()) == sound)
}

/// 영어 이름의 음절 수. 한글로 적으면 이보다 줄지 않는다.
fn syllables(name: &str) -> usize {
    name.split(|c| !"aeiouy".contains(c)).filter(|vowels| !vowels.is_empty()).count().max(1)
}

/// 영어 이름의 첫 모음을 이 글자의 모음으로 적을 수 있는가. "으"는 자음만 있는 자리에 쓰므로 언제나 맞다.
fn fits_first_vowel(name: &str, first: char) -> bool {
    const VOWELS: [&str; 21] = [
        "a", "ae", "a", "ae", "aeou", "ae", "eou", "ae", "o", "a", "ae", "o", "o", "ou", "ou", "e", "iu", "ou", "aeiouy", "iu", "eiy",
    ];
    let written = VOWELS[(first as usize - '가' as usize) % 588 / 28];
    let rest = name.strip_prefix('y').filter(|rest| rest.starts_with(|c| "aeiou".contains(c))).unwrap_or(name);
    rest.chars().find(|c| "aeiouy".contains(*c)).is_some_and(|vowel| written.contains(vowel) || (vowel == 'i' && written == "a"))
}

/// 질문이 부르는 프로젝트들.
#[derive(Debug, Default, PartialEq)]
pub struct Named {
    /// 폴더 이름이나 별명으로 불렀다.
    pub by_name: Vec<String>,
    /// 소개 제목의 낱말만 나왔다("회계장부"). 보통 말일 수도 있으므로 검색 범위에만 넣는다.
    pub by_topic: Vec<String>,
}

/// 이름 하나와 그 이름을 가진 프로젝트들.
type Names = BTreeMap<String, BTreeSet<String>>;

#[derive(Default)]
struct Vocabulary {
    /// 폴더 이름과 별명(소문자, 구분 기호 없음)
    written: Names,
    /// 한글로 옮겨 적을 수 있는 영어 이름. 폴더 이름 전체 또는 그 한 부분이다.
    spoken: Names,
    /// 소개 제목의 한글 낱말
    topics: Names,
}

fn add(names: &mut Names, name: String, project: &str) {
    names.entry(name).or_default().insert(project.to_string());
}

/// 소개 제목의 낱말은 `words`에 있는 것만 남긴다. 모두 남기면 항목 수만큼 본문을 뒤져야 한다.
fn vocabulary(nodes: &[Node], words: &[String]) -> Vocabulary {
    let mut names = Vocabulary::default();
    for node in nodes.iter().filter(|n| n.project != GLOBAL_PROJECT && !n.project.is_empty()) {
        let project = node.project.as_str();
        let whole = squeeze(project);
        let parts: Vec<String> = chunks(project).map(str::to_lowercase).collect();
        let least = if parts.len() == 1 { MIN_SOUNDS } else { MIN_PART_SOUNDS };
        for part in parts.iter().chain([&whole]).filter(|part| part.is_ascii() && sounds(part).len() >= least) {
            add(&mut names.spoken, part.clone(), project);
        }
        add(&mut names.written, whole, project);
        for alias in node.tags.iter().filter_map(|tag| tag.strip_prefix(ALIAS_TAG)) {
            add(&mut names.written, squeeze(alias), project);
        }
        if is_overview(node) {
            for word in chunks(&node.title).filter(|w| w.chars().all(is_hangul)) {
                add(&mut names.topics, word.to_string(), project);
            }
        }
    }
    let is_long = |name: &String| name.chars().count() >= MIN_NAME;
    names.written.retain(|name, _| is_long(name));
    names.spoken.retain(|_, projects| projects.len() <= MAX_SHARED);
    // 여러 프로젝트의 항목에 나오는 낱말은 어느 프로젝트의 이름도 아니다.
    names.topics.retain(|word, _| is_long(word) && is_written(word, words) && used_by(word, nodes).len() <= MAX_SHARED);
    names
}

fn used_by<'a>(word: &str, nodes: &'a [Node]) -> HashSet<&'a str> {
    nodes
        .iter()
        .filter(|n| n.title.contains(word) || n.content.contains(word))
        .map(|n| n.project.as_str())
        .filter(|project| *project != GLOBAL_PROJECT)
        .collect()
}

/// 질문의 낱말들이 이 이름으로 시작하는 곳이 있는가. 이름이 여러 덩어리("파란 새")일 수 있어 이어 붙여 비교한다.
fn is_written(name: &str, words: &[String]) -> bool {
    let latin = |c: char| c.is_ascii_alphanumeric();
    (0..words.len()).any(|i| {
        let rest = words[i..].concat();
        // 영문 이름은 같은 덩어리에서 영문이 이어지면 다른 낱말이다.
        rest.strip_prefix(name)
            .is_some_and(|after| words[i].len() == name.len() || !name.ends_with(latin) || !after.starts_with(latin))
    })
}

/// 지금 작업하는 프로젝트를 부르는 말은 빼고 본다.
pub fn named_projects(prompt: &str, nodes: &[Node], current: &str) -> Named {
    let words: Vec<String> = chunks(prompt).map(str::to_lowercase).collect();
    let names = vocabulary(nodes, &words);
    let written = |names: &'_ Names| -> BTreeSet<String> {
        let found = names.iter().filter(|(name, _)| is_written(name, &words)).map(|(_, projects)| projects);
        found.filter(|projects| !projects.contains(current)).flatten().cloned().collect()
    };
    let mut by_name = written(&names.written);
    let heard = names.spoken.iter().filter(|(name, _)| words.iter().any(|word| is_spoken(name, word))).map(|(_, projects)| projects);
    by_name.extend(heard.filter(|projects| !projects.contains(current)).flatten().cloned());
    let mut by_topic = written(&names.topics);
    by_topic.retain(|project| !by_name.contains(project));
    let few = |projects: BTreeSet<String>| if projects.len() > MAX_NAMED { Vec::new() } else { projects.into_iter().collect() };
    Named { by_name: few(by_name), by_topic: few(by_topic) }
}
