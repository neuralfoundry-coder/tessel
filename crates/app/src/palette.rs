//! Command palette items and fuzzy filtering that understands Hangul.

use protocol::SessionId;

use crate::keymap::{Action, Keymap};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteCommand {
    Action(Action),
    /// Open a new tab with the named profile.
    Profile(String),
    /// Switch to a session.
    Session(SessionId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteItem {
    pub command: PaletteCommand,
    pub label: String,
    /// Extra text to match that is not shown, such as the action's English id.
    pub keywords: String,
    pub shortcut: Option<String>,
}

/// Items for every action that makes sense in the palette, then one per profile.
pub fn default_items<'a>(
    keymap: &Keymap,
    profiles: impl IntoIterator<Item = &'a str>,
) -> Vec<PaletteItem> {
    let actions = Action::all().into_iter().filter(|action| {
        // Profiles get named entries; the others only make sense as keys.
        !matches!(
            action,
            Action::NewTabWithProfile(_)
                | Action::SelectTab(_)
                | Action::CopyOrPassThrough
                | Action::CommandPalette
        )
    });
    let mut items: Vec<_> = actions
        .map(|action| PaletteItem {
            command: PaletteCommand::Action(action),
            label: action.label(),
            keywords: action.id().replace('_', " "),
            shortcut: keymap.shortcut(action),
        })
        .collect();
    items.extend(profiles.into_iter().enumerate().map(|(i, name)| {
        PaletteItem {
            command: PaletteCommand::Profile(name.to_owned()),
            label: format!("새 탭: {name}"),
            keywords: "new tab profile".to_owned(),
            shortcut: u8::try_from(i + 1)
                .ok()
                .and_then(|n| keymap.shortcut(Action::NewTabWithProfile(n))),
        }
    }));
    items
}

/// Returns the matching items, best first. Every word of the query must match, each as a
/// subsequence. A choseong matches any syllable that starts with it (`ㅅㅌ` finds `새 탭`),
/// and the last syllable matches while it is still being typed.
pub fn filter<'a>(query: &str, items: &'a [PaletteItem]) -> Vec<&'a PaletteItem> {
    let words: Vec<_> = query.split_whitespace().map(readings).collect();
    let mut scored: Vec<_> = items
        .iter()
        .filter_map(|item| {
            let label: Vec<char> = lowercase(&item.label);
            let keywords: Vec<char> = lowercase(&item.keywords);
            let total = words.iter().try_fold(0, |total, readings| {
                let in_label = best_score(readings, &label).map(|s| s + LABEL_BONUS);
                let in_keywords = best_score(readings, &keywords);
                Some(total + in_label.max(in_keywords)?)
            })?;
            Some((total, label.len(), item))
        })
        .collect();
    if !words.is_empty() {
        // Stable, so equal items keep their given order.
        scored.sort_by_key(|(score, len, _)| (std::cmp::Reverse(*score), *len));
    }
    scored.into_iter().map(|(_, _, item)| item).collect()
}

const LABEL_BONUS: i32 = 8;
const MATCH: i32 = 16;
/// An exact character says more than a choseong or an unfinished syllable.
const EXACT_BONUS: i32 = 4;
const CONSECUTIVE_BONUS: i32 = 14;
/// `새탭` should find `새 탭`. Together with the word start bonus this stays just below
/// the bonus for truly adjacent characters.
const ACROSS_SPACE_BONUS: i32 = 3;
const WORD_START_BONUS: i32 = 10;
const TEXT_START_BONUS: i32 = 6;
const MAX_GAP_PENALTY: usize = 10;
/// Cancels what the extra character of a split reading earns, so that `검` prefers `검색`
/// to `거미`.
const SPLIT_READING_PENALTY: i32 = MATCH + EXACT_BONUS + CONSECUTIVE_BONUS;

fn lowercase(text: &str) -> Vec<char> {
    text.chars().flat_map(char::to_lowercase).collect()
}

/// The ways to read a query word, most literal first. An IME puts a consonant under the previous syllable
/// until a vowel follows, so `새탭` passes through `샡`; also read that as `새ㅌ`.
fn readings(word: &str) -> Vec<Vec<char>> {
    let mut chars = Vec::new();
    for c in lowercase(word) {
        match split_cluster(c) {
            Some((a, b)) => chars.extend([a, b]),
            None => chars.push(c),
        }
    }
    let mut readings = vec![chars.clone()];
    if let Some(s) = chars.last().and_then(|c| Syllable::parse(*c))
        && s.jong != 0
    {
        let jong = JONGSEONG[s.jong];
        // A cluster gives up only its second consonant.
        let (kept, moved) = match split_cluster(jong) {
            Some((a, b)) => (JONGSEONG.iter().position(|j| *j == a).unwrap_or(0), b),
            None => (0, jong),
        };
        chars.pop();
        chars.push(Syllable { jong: kept, ..s }.compose());
        chars.push(moved);
        readings.push(chars);
    }
    readings
}

fn best_score(readings: &[Vec<char>], text: &[char]) -> Option<i32> {
    readings
        .iter()
        .enumerate()
        .filter_map(|(i, query)| Some(score(query, text)? - i as i32 * SPLIT_READING_PENALTY))
        .max()
}

/// Best score of `query` as a subsequence of `text`.
fn score(query: &[char], text: &[char]) -> Option<i32> {
    // `row[j]`: best score with the current query character matched at `text[j]`.
    let mut row: Vec<Option<i32>> = vec![None; text.len()];
    for (i, q) in query.iter().enumerate() {
        let is_last = i + 1 == query.len();
        let mut next = vec![None; text.len()];
        for (j, t) in text.iter().enumerate() {
            let Some(quality) = match_char(*q, *t, is_last) else {
                continue;
            };
            let word_start = j == 0 || !text[j - 1].is_alphanumeric();
            let place = if word_start { WORD_START_BONUS } else { 0 }
                + if j == 0 { TEXT_START_BONUS } else { 0 };
            let before = if i == 0 {
                Some(-(j.min(MAX_GAP_PENALTY) as i32))
            } else {
                (0..j)
                    .filter_map(|k| {
                        let skipped = &text[k + 1..j];
                        let link = match skipped.iter().filter(|c| !c.is_whitespace()).count() {
                            0 if skipped.is_empty() => CONSECUTIVE_BONUS,
                            0 => ACROSS_SPACE_BONUS,
                            gap => -(gap.min(MAX_GAP_PENALTY) as i32),
                        };
                        Some(row[k]? + link)
                    })
                    .max()
            };
            next[j] = before.map(|b| b + quality + place);
        }
        row = next;
    }
    row.into_iter().flatten().max()
}

fn match_char(q: char, t: char, is_last: bool) -> Option<i32> {
    if q == t {
        return Some(MATCH + EXACT_BONUS);
    }
    let target = Syllable::parse(t)?;
    if q == CHOSEONG[target.cho] {
        return Some(MATCH);
    }
    let typed = Syllable::parse(q)?;
    (is_last && typed.may_become(&target)).then_some(MATCH)
}

const CHOSEONG: [char; 19] = [
    'ㄱ', 'ㄲ', 'ㄴ', 'ㄷ', 'ㄸ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅃ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅉ', 'ㅊ', 'ㅋ',
    'ㅌ', 'ㅍ', 'ㅎ',
];
const JUNGSEONG: [char; 21] = [
    'ㅏ', 'ㅐ', 'ㅑ', 'ㅒ', 'ㅓ', 'ㅔ', 'ㅕ', 'ㅖ', 'ㅗ', 'ㅘ', 'ㅙ', 'ㅚ', 'ㅛ', 'ㅜ', 'ㅝ', 'ㅞ',
    'ㅟ', 'ㅠ', 'ㅡ', 'ㅢ', 'ㅣ',
];
/// Index 0 means no final consonant.
const JONGSEONG: [char; 28] = [
    '\0', 'ㄱ', 'ㄲ', 'ㄳ', 'ㄴ', 'ㄵ', 'ㄶ', 'ㄷ', 'ㄹ', 'ㄺ', 'ㄻ', 'ㄼ', 'ㄽ', 'ㄾ', 'ㄿ', 'ㅀ',
    'ㅁ', 'ㅂ', 'ㅄ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅊ', 'ㅋ', 'ㅌ', 'ㅍ', 'ㅎ',
];

/// Splits a consonant cluster, which an IME also makes from two separate choseong.
fn split_cluster(c: char) -> Option<(char, char)> {
    Some(match c {
        'ㄳ' => ('ㄱ', 'ㅅ'),
        'ㄵ' => ('ㄴ', 'ㅈ'),
        'ㄶ' => ('ㄴ', 'ㅎ'),
        'ㄺ' => ('ㄹ', 'ㄱ'),
        'ㄻ' => ('ㄹ', 'ㅁ'),
        'ㄼ' => ('ㄹ', 'ㅂ'),
        'ㄽ' => ('ㄹ', 'ㅅ'),
        'ㄾ' => ('ㄹ', 'ㅌ'),
        'ㄿ' => ('ㄹ', 'ㅍ'),
        'ㅀ' => ('ㄹ', 'ㅎ'),
        'ㅄ' => ('ㅂ', 'ㅅ'),
        _ => return None,
    })
}

/// A precomposed Hangul syllable as indices into the letter tables.
#[derive(Clone, Copy)]
struct Syllable {
    cho: usize,
    jung: usize,
    jong: usize,
}

impl Syllable {
    fn parse(c: char) -> Option<Self> {
        if !('가'..='힣').contains(&c) {
            return None;
        }
        let i = c as usize - '가' as usize;
        Some(Self {
            cho: i / 588,
            jung: i % 588 / 28,
            jong: i % 28,
        })
    }

    fn compose(self) -> char {
        let i = (self.cho * 21 + self.jung) * 28 + self.jong;
        char::from_u32('가' as u32 + i as u32).unwrap_or('가')
    }

    /// Whether typing more letters into this syllable can produce `target`.
    fn may_become(&self, target: &Self) -> bool {
        if self.cho != target.cho {
            return false;
        }
        if self.jung != target.jung {
            let compounds: &[char] = match JUNGSEONG[self.jung] {
                'ㅗ' => &['ㅘ', 'ㅙ', 'ㅚ'],
                'ㅜ' => &['ㅝ', 'ㅞ', 'ㅟ'],
                'ㅡ' => &['ㅢ'],
                _ => &[],
            };
            return self.jong == 0 && compounds.contains(&JUNGSEONG[target.jung]);
        }
        self.jong == 0
            || self.jong == target.jong
            || split_cluster(JONGSEONG[target.jong]).is_some_and(|(a, _)| a == JONGSEONG[self.jong])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(labels: &[&str]) -> Vec<PaletteItem> {
        labels
            .iter()
            .enumerate()
            .map(|(i, label)| PaletteItem {
                command: PaletteCommand::Session(i as u64),
                label: label.to_string(),
                keywords: String::new(),
                shortcut: None,
            })
            .collect()
    }

    fn found(query: &str, labels: &[&str]) -> Vec<String> {
        filter(query, &items(labels))
            .iter()
            .map(|i| i.label.clone())
            .collect()
    }

    fn top_action(query: &str) -> Option<PaletteCommand> {
        let items = default_items(&Keymap::default(), ["Windows PowerShell", "명령 프롬프트"]);
        filter(query, &items).first().map(|i| i.command.clone())
    }

    #[test]
    fn empty_query_keeps_everything_in_order() {
        assert_eq!(found("  ", &["b", "a", "cc"]), ["b", "a", "cc"]);
    }

    #[test]
    fn latin_fuzzy_ranking() {
        let labels = ["Unset Tab", "Split Right", "New Tab", "Next Tab Bar"];
        assert_eq!(
            found("NT", &labels),
            ["New Tab", "Next Tab Bar", "Unset Tab"]
        );
        assert_eq!(found("right split", &labels), ["Split Right"]);
        assert!(found("xyz", &labels).is_empty());
        assert_eq!(found("tab", &["t a b", "table", "a tab"])[0], "table");
    }

    #[test]
    fn hangul_syllables_and_choseong() {
        let labels = ["탭 닫기", "새 탭", "새 창", "모든 세션 종료"];
        assert_eq!(found("새탭", &labels), ["새 탭"]);
        assert_eq!(found("ㅅㅌ", &labels), ["새 탭"]);
        assert_eq!(found("ㅅ", &labels)[..2], ["새 탭", "새 창"]);
        assert_eq!(found("ㅁㄷ ㅈㄹ", &labels), ["모든 세션 종료"]);
        assert_eq!(found("세ㅅ", &labels), ["모든 세션 종료"]);
        assert!(found("ㅋ", &labels).is_empty());
    }

    #[test]
    fn matches_every_step_of_typing() {
        // What an IME shows while `새탭` and `왼쪽` are typed.
        for step in ["ㅅ", "새", "샡", "새태", "새탭"] {
            assert_eq!(found(step, &["새 탭"]).len(), 1, "{step}");
        }
        for step in ["ㅇ", "오", "외", "왼", "왼ㅉ", "왼쪼", "왼쪽"] {
            assert_eq!(found(step, &["왼쪽 창"]).len(), 1, "{step}");
        }
        // ㄱ then ㅅ becomes the cluster ㄳ; 닭 passes through 달.
        assert_eq!(found("ㄳ", &["검색"]).len(), 1);
        assert_eq!(found("달", &["닭"]).len(), 1);
        assert_eq!(found("갌", &["갈사람"]).len(), 1);
    }

    #[test]
    fn unfinished_syllables_match_only_at_the_end() {
        assert!(found("타기", &["탭 닫기"]).is_empty());
        assert!(found("각", &["가"]).is_empty());
    }

    #[test]
    fn exact_text_beats_choseong() {
        assert_eq!(found("검", &["거미 검", "검색"])[0], "검색");
        assert_eq!(found("ㄱ", &["검색", "ㄱ"])[0], "ㄱ");
    }

    #[test]
    fn finds_actions_by_label_and_id() {
        assert_eq!(
            top_action("ㅅ ㅌ"),
            Some(PaletteCommand::Action(Action::NewTab))
        );
        assert_eq!(
            top_action("new tab"),
            Some(PaletteCommand::Action(Action::NewTab))
        );
        assert_eq!(
            top_action("rerun"),
            Some(PaletteCommand::Action(Action::RerunBlock))
        );
        assert_eq!(
            top_action("설정"),
            Some(PaletteCommand::Action(Action::OpenConfig))
        );
        assert_eq!(
            top_action("powershell"),
            Some(PaletteCommand::Profile("Windows PowerShell".into()))
        );
    }

    #[test]
    fn default_items_carry_shortcuts() {
        let items = default_items(&Keymap::default(), ["PowerShell"]);
        let shortcut = |command| {
            items
                .iter()
                .find(|i| i.command == command)
                .unwrap()
                .shortcut
                .clone()
                .unwrap()
        };
        assert_eq!(
            shortcut(PaletteCommand::Action(Action::NewTab)),
            "Ctrl+Shift+T"
        );
        assert_eq!(
            shortcut(PaletteCommand::Profile("PowerShell".into())),
            "Ctrl+Shift+1"
        );
    }
}
