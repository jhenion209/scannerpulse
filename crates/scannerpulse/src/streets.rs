//! Misheard street names. A speech model writes a street's name by ear. The
//! street list (`streets import`) knows which streets have which house
//! numbers, so an address with no such street, where a street that sounds
//! alike has the number, was likely misheard. The call is then heard a second
//! time with the likely addresses as the prompt, and when that gives the same
//! street, or a name that is said the same, the street's name is written in
//! place of the heard one: `1200 North Larkmore Avenue` becomes
//! `1200 North Larkmoor Avenue`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use sqlx::{Connection, PgConnection, PgPool};

/// A street is suggested from this score up, and only this far ahead of the
/// next one. Measured on one site's calls: of 109 names that a second listen
/// agreed with, 108 were right.
const SCORE: f64 = 0.78;
const LEAD: f64 = 0.03;

/// What a street gains when its type was heard too.
const KIND_HEARD: f64 = 0.05;

/// Two names with one sound key are said the same when they also share this
/// much of their letters. The key alone is too rough: it has one key for
/// "Baylen" and "Beelin".
const SAID_THE_SAME: f64 = 0.65;

/// The streets a second listen is given for one address.
const HINTS: usize = 3;

/// A house number (also as it is read out: `10,001`, `1-2-0-0`), a side of
/// town and the next four words.
static ADDRESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b([0-9]{1,3}(?:,[0-9]{3})+|[0-9]{2,5}|[0-9](?:-[0-9]){1,4})[,.]?\s+(north|south|east|west|[nsew])\b[,.]?\s+((?:(?:st\.|[a-z0-9'’-]+) ?){1,4})",
    )
    .unwrap()
});

static VOWELS: LazyLock<Regex> = LazyLock::new(|| Regex::new("[aeiouy][aeiouywh]*").unwrap());

/// The street types people say, and how the list writes them.
const SAID_KINDS: [(&str, &str); 28] = [
    ("street", "St"),
    ("st", "St"),
    ("avenue", "Ave"),
    ("ave", "Ave"),
    ("av", "Ave"),
    ("drive", "Dr"),
    ("dr", "Dr"),
    ("court", "Ct"),
    ("ct", "Ct"),
    ("circle", "Cir"),
    ("cir", "Cir"),
    ("lane", "Ln"),
    ("ln", "Ln"),
    ("road", "Rd"),
    ("rd", "Rd"),
    ("boulevard", "Blvd"),
    ("blvd", "Blvd"),
    ("place", "Pl"),
    ("pl", "Pl"),
    ("parkway", "Pkwy"),
    ("pkwy", "Pkwy"),
    ("terrace", "Ter"),
    ("ter", "Ter"),
    ("way", "Way"),
    ("trail", "Trl"),
    ("trl", "Trl"),
    ("highway", "Hwy"),
    ("hwy", "Hwy"),
];

/// The street types in the list's files, to tell a street's name from them.
const KINDS: &str = "St Ave Dr Ct Cir Ln Rd Blvd Pl Pkwy Ter Way Trl Xing Loop Pt Hwy Cv Row Run \
    Sq Plz Pass Aly Walk Path Holw Rdg Expy Fwy Byp Brg Park Pike Spur Gln Cres Bnd Crk Vw Trce \
    Hl Hls Vlg Cswy Crst Grv Hts Is Lk Lndg Mnr Mdw Mdws Orch Shrs Sta Vly Vis";

const DIRECTIONS: &str = "N S E W NE NW SE SW";

const ORDINALS: &str = "first second third fourth fifth sixth seventh eighth ninth tenth eleventh \
    twelfth thirteenth";

/// Spellings and the sounds they stand for, replaced in this order. C, S and
/// T are the sounds of "ch", "sh" and "th".
const SOUNDS: [(&str, &str); 22] = [
    ("tch", "C"),
    ("sch", "sk"),
    ("ch", "C"),
    ("sh", "S"),
    ("th", "T"),
    ("ph", "f"),
    ("ck", "k"),
    ("qu", "kw"),
    ("wr", "r"),
    ("wh", "w"),
    ("kn", "n"),
    ("gh", ""),
    ("dg", "j"),
    ("x", "ks"),
    ("ce", "se"),
    ("ci", "si"),
    ("cy", "sy"),
    ("c", "k"),
    ("ge", "je"),
    ("gi", "ji"),
    ("gy", "jy"),
    ("z", "s"),
];

/// Sounds a radio blurs: one heard for another of its group is half an error.
const CLOSE: [&str; 9] = ["bp", "dt", "gk", "vf", "sSCj", "mn", "Tft", "aio", "lr"];

/// One side of one block of a street.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub name: String,
    pub direction: String,
    pub kind: String,
    pub low: i32,
    pub high: i32,
}

/// The blocks in a table of address ranges: the `.dbf` (dBASE III) of a US
/// Census Bureau ADDRFEAT file, one a county.
pub fn read_dbf(data: &[u8]) -> Result<Vec<Block>, String> {
    let short = || "the file is cut short".to_string();
    let number = |at: usize, bytes: usize| {
        let bytes = data.get(at..at + bytes).ok_or_else(short)?;
        Ok::<_, String>(bytes.iter().rev().fold(0, |n, b| n << 8 | usize::from(*b)))
    };
    let (records, head, size) = (number(4, 4)?, number(8, 2)?, number(10, 2)?);
    let mut columns = HashMap::new();
    // Each record begins with a byte that says whether it is deleted.
    let mut end = 1;
    let (described, _) = data.get(32..head).ok_or_else(short)?.as_chunks::<32>();
    for column in described {
        let name = column[..11].split(|b| *b == 0).next().unwrap_or_default();
        let start = end;
        end += usize::from(column[16]);
        columns.insert(String::from_utf8_lossy(name).into_owned(), start..end);
    }
    let column = |name: &str| {
        columns
            .get(name)
            .cloned()
            .ok_or_else(|| format!("no column {name}: it is not a table of address ranges"))
    };
    let full = column("FULLNAME")?;
    let sides = [
        (column("LFROMHN")?, column("LTOHN")?),
        (column("RFROMHN")?, column("RTOHN")?),
    ];
    if size < end {
        return Err("its records are shorter than its columns".to_string());
    }
    let rows = data.get(head..head + records * size).ok_or_else(short)?;
    let mut blocks = Vec::new();
    for row in rows.chunks_exact(size).filter(|row| row[0] != b'*') {
        let (direction, name, kind) = split_name(&String::from_utf8_lossy(&row[full.clone()]));
        let house = |at: &Range<usize>| {
            let text = std::str::from_utf8(&row[at.clone()]).ok()?;
            text.trim().parse::<i32>().ok()
        };
        for (from, to) in &sides {
            if let (Some(from), Some(to)) = (house(from), house(to))
                && !name.is_empty()
            {
                blocks.push(Block {
                    name: name.clone(),
                    direction: direction.clone(),
                    kind: kind.clone(),
                    low: from.min(to),
                    high: from.max(to),
                });
            }
        }
    }
    if blocks.is_empty() {
        return Err("it holds no address ranges".to_string());
    }
    Ok(blocks)
}

/// Whether a list of words has this one.
fn is_in(list: &str, word: &str) -> bool {
    list.split_whitespace().any(|w| w == word)
}

/// "N Larkmoor Ave" as its direction, name and type. A direction behind the
/// type is left out.
fn split_name(full: &str) -> (String, String, String) {
    // No control characters: the name goes into the text of a call.
    let full = full.replace(char::is_control, " ");
    let mut words: Vec<&str> = full.split_whitespace().collect();
    let mut direction = "";
    if words.len() > 1 && is_in(DIRECTIONS, words[0]) {
        direction = words.remove(0);
    }
    if words.len() > 1 && is_in(DIRECTIONS, words[words.len() - 1]) {
        words.pop();
    }
    let mut kind = "";
    if words.len() > 1 && is_in(KINDS, words[words.len() - 1]) {
        kind = words.pop().unwrap_or_default();
    }
    (direction.to_string(), words.join(" "), kind.to_string())
}

/// The name of each block's street, in one spelling for each street. The files
/// have some streets in two ("Larkmoor" and "Lark Moor"), which would stand
/// against each other as two streets, so that neither is ever written.
fn one_spelling(blocks: &[Block]) -> Vec<String> {
    let joined = |block: &Block| match block.name.split_once(' ') {
        Some((clan @ ("Mc" | "Mac"), rest)) => format!("{clan}{rest}"),
        _ => block.name.clone(),
    };
    let names: Vec<String> = blocks.iter().map(joined).collect();
    let mut spellings: HashMap<String, BTreeMap<&str, usize>> = HashMap::new();
    for name in &names {
        let found = spellings.entry(plain(name)).or_default();
        *found.entry(name).or_default() += 1;
    }
    // The commonest one, but "MacLarkin" however often the files have it as
    // "Maclarkin": a capital inside a word is left out, never made up.
    let inner_capital = |name: &str| {
        let mut pairs = name.as_bytes().windows(2);
        pairs.any(|pair| pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase())
    };
    let kept = |name: &String| {
        let found = spellings[&plain(name)].iter();
        let best = found.max_by_key(|(name, times)| (inner_capital(name), **times));
        best.map_or_else(|| name.clone(), |(best, _)| best.to_string())
    };
    names.iter().map(kept).collect()
}

/// Replaces the street list, at once; an empty one ends the corrections.
pub async fn replace(conn: &mut PgConnection, blocks: &[Block]) -> sqlx::Result<()> {
    let text = |of: fn(&Block) -> &String| blocks.iter().map(of).cloned().collect::<Vec<_>>();
    let mut tx = conn.begin().await?;
    sqlx::query("DELETE FROM streets").execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO streets (name, direction, kind, low, high) \
         SELECT * FROM unnest($1::text[], $2::text[], $3::text[], $4::integer[], $5::integer[])",
    )
    .bind(one_spelling(blocks))
    .bind(text(|b| &b.direction))
    .bind(text(|b| &b.kind))
    .bind(blocks.iter().map(|b| b.low).collect::<Vec<_>>())
    .bind(blocks.iter().map(|b| b.high).collect::<Vec<_>>())
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// How many streets the list holds, and how many sides of blocks.
pub async fn held(db: impl sqlx::PgExecutor<'_>) -> sqlx::Result<(i64, i64)> {
    sqlx::query_as("SELECT count(DISTINCT name), count(*) FROM streets")
        .fetch_one(db)
        .await
}

/// An address as it was heard.
struct Address<'t> {
    number: i32,
    side: &'static str,
    /// What the street's name may be: one to three words behind the direction,
    /// up to a type.
    names: Vec<Name<'t>>,
}

struct Name<'t> {
    text: &'t str,
    /// Where in the call's text it is.
    place: Range<usize>,
    /// The type right behind the name, as the list writes it.
    kind: Option<&'static str>,
}

/// A street with the heard number, on the heard side of town.
#[derive(sqlx::FromRow)]
struct Street {
    name: String,
    kinds: Vec<String>,
}

/// An address that no street of the list has, and the street likely meant.
#[derive(Debug, Clone, PartialEq)]
pub struct Doubt {
    number: i32,
    side: &'static str,
    street: String,
    /// The streets a second listen is given, this one among them.
    hints: Vec<String>,
    /// Where in the text the heard name is.
    heard: Range<usize>,
}

/// The addresses in a machine's `text` that were likely misheard, in the order
/// they were said.
pub async fn doubts(db: &PgPool, text: &str) -> sqlx::Result<Vec<Doubt>> {
    let mut doubts = Vec::new();
    for address in addresses(text) {
        // A block's range may lack its far side: 1299 beside 1200 to 1298.
        let streets: Vec<Street> = sqlx::query_as(
            "SELECT name, array_agg(DISTINCT kind) AS kinds FROM streets \
             WHERE $1 BETWEEN low AND high + 1 \
               AND (direction = '' OR strpos(direction, $2) > 0) \
             GROUP BY name ORDER BY name",
        )
        .bind(address.number)
        .bind(&address.side[..1])
        .fetch_all(db)
        .await?;
        doubts.extend(doubt(&address, &streets));
    }
    Ok(doubts)
}

/// The addresses a second listen is given, once for an address said twice.
/// Their order says nothing about which is likeliest, so that it cannot sway
/// the answer.
pub fn hints(doubts: &[Doubt]) -> Vec<String> {
    let address = |d: &Doubt, street: &String| format!("{} {} {street}", d.number, d.side);
    let said = |d: &Doubt| (d.number, d.side, d.street.clone());
    let mut seen = HashSet::new();
    doubts
        .iter()
        .filter(|d| seen.insert(said(d)))
        .flat_map(|d| d.hints.iter().map(move |street| address(d, street)))
        .collect()
}

/// `text` with the likely street's name in place of the heard one, at each
/// doubted address on which `second`, the same call heard again with the
/// hints, agrees.
pub fn corrected(text: &str, doubts: &[Doubt], second: &str) -> String {
    let mut corrected = text.to_string();
    // The last one first: a new name moves only what is behind it.
    for doubt in doubts.iter().rev().filter(|d| agrees(d, second)) {
        corrected.replace_range(doubt.heard.clone(), &doubt.street);
    }
    corrected
}

/// Whether `second` gives the likely street at the doubted address, or none of
/// the hints but a name that is said the same: a model that writes "Larkmore"
/// again has heard nothing that speaks against Larkmoor.
fn agrees(doubt: &Doubt, second: &str) -> bool {
    let doubted = |a: &Address| (a.number, a.side) == (doubt.number, doubt.side);
    let Some(address) = addresses(second).find(doubted) else {
        return false;
    };
    let hint = |name: &Name| doubt.hints.iter().find(|h| plain(h) == plain(name.text));
    match address.names.iter().rev().find_map(hint) {
        Some(street) => *street == doubt.street,
        None => address.names.iter().any(|name| {
            sound(name.text) == sound(&doubt.street)
                && alike(&plain(name.text), &plain(&doubt.street), &[]) >= SAID_THE_SAME
        }),
    }
}

fn addresses(text: &str) -> impl Iterator<Item = Address<'_>> {
    ADDRESS.captures_iter(text).filter_map(|found| {
        let digits: String = found[1].chars().filter(char::is_ascii_digit).collect();
        let side = side(&found[2])?;
        let tail = found.get(3)?;
        let mut words = Vec::new();
        let mut start = tail.start();
        for word in tail.as_str().split(' ').filter(|w| !w.is_empty()) {
            words.push((start, word));
            start += word.len() + 1;
        }
        // "1200 North, East Larkmoor", "1200 North of Larkmoor": the name may
        // begin at the second word, and is not the first one alone.
        let first = words.first()?.1;
        let led = words.len() > 1
            && (self::side(first).is_some() || is_in("of and at", &first.to_lowercase()));
        let mut names = Vec::new();
        for from in 0..=usize::from(led) {
            for (n, (at, word)) in words.iter().enumerate().skip(from).take(3) {
                if n > from && kind(word).is_some() {
                    break;
                }
                if led && n == 0 {
                    continue;
                }
                let place = words[from].0..at + word.len();
                names.push(Name {
                    text: &text[place.clone()],
                    place,
                    kind: words.get(n + 1).and_then(|(_, behind)| kind(behind)),
                });
            }
        }
        Some(Address {
            number: digits.parse().ok()?,
            side,
            names,
        })
    })
}

fn side(word: &str) -> Option<&'static str> {
    ["North", "South", "East", "West"]
        .into_iter()
        .find(|side| side.eq_ignore_ascii_case(word) || side[..1].eq_ignore_ascii_case(word))
}

fn kind(word: &str) -> Option<&'static str> {
    let word = word.trim_end_matches('.');
    SAID_KINDS
        .iter()
        .find(|(said, _)| said.eq_ignore_ascii_case(word))
        .map(|(_, kind)| *kind)
}

/// The street an address likely means, when it is none of `streets` as heard.
fn doubt(address: &Address, streets: &[Street]) -> Option<Doubt> {
    let listed = |name: &Name| streets.iter().any(|s| plain(&s.name) == plain(name.text));
    if address.names.iter().any(listed) {
        return None;
    }
    let mut scored: Vec<(f64, &Name, &Street)> = streets
        .iter()
        .filter(|street| !numbered(&street.name))
        .filter_map(|street| {
            let names = address.names.iter().filter(|name| !numbered(name.text));
            names
                .map(|name| (score(name, street), name, street))
                .max_by(|a, b| a.0.total_cmp(&b.0))
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let &(best, name, street) = scored.first()?;
    let next = scored.get(1).map_or(0.0, |s| s.0);
    if best < SCORE || best - next < LEAD {
        return None;
    }
    let mut hints: Vec<String> = scored
        .iter()
        .take(HINTS)
        .map(|s| s.2.name.clone())
        .collect();
    hints.sort();
    Some(Doubt {
        number: address.number,
        side: address.side,
        street: street.name.clone(),
        hints,
        heard: name.place.clone(),
    })
}

/// Whether a name has a number in it: it is right or another street, never
/// "alike".
fn numbered(name: &str) -> bool {
    let first = name.split(' ').next().unwrap_or_default();
    name.contains(|c: char| c.is_ascii_digit()) || is_in(ORDINALS, &first.to_lowercase())
}

/// How alike a heard name and a street's are: 1 for the same, half by their
/// letters and half by their sound, and a little more when the type fits.
fn score(name: &Name, street: &Street) -> f64 {
    let letters = alike(&plain(name.text), &plain(&street.name), &[]);
    let sounds = alike(&sound(name.text), &sound(&street.name), &CLOSE);
    let fits = name
        .kind
        .is_some_and(|heard| street.kinds.iter().any(|k| k == heard));
    (letters + sounds) / 2.0 + if fits { KIND_HEARD } else { 0.0 }
}

/// 1 less the share of characters to replace, remove or add to turn `a` into
/// `b`; one replaced by another of its `close` group counts half.
fn alike(a: &str, b: &str, close: &[&str]) -> f64 {
    let mut previous: Vec<f64> = (0..=b.len()).map(|n| n as f64).collect();
    for (i, x) in a.chars().enumerate() {
        let mut current = vec![i as f64 + 1.0];
        for (j, y) in b.chars().enumerate() {
            let replaced = if x == y {
                0.0
            } else if close
                .iter()
                .any(|group| group.contains(x) && group.contains(y))
            {
                0.5
            } else {
                1.0
            };
            let edits = (previous[j] + replaced)
                .min(previous[j + 1] + 1.0)
                .min(current[j] + 1.0);
            current.push(edits);
        }
        previous = current;
    }
    1.0 - previous[b.len()] / a.len().max(b.len()).max(1) as f64
}

/// A name's letters and digits in lowercase, with the abbreviations that are
/// read out in full: "Saint Larkmoor" and "St. Larkmoor" are `stlarkmoor`.
fn plain(name: &str) -> String {
    let word = |word: &str| match word.to_lowercase().as_str() {
        "saint" => "st".to_string(),
        "mount" => "mt".to_string(),
        "fort" => "ft".to_string(),
        other => other.chars().filter(char::is_ascii_alphanumeric).collect(),
    };
    name.split(' ').map(word).collect()
}

/// A rough key of how a name sounds: names that sound alike get keys that are
/// the same or nearly so.
fn sound(name: &str) -> String {
    let mut key = plain(name);
    if let Some(rest) = key.strip_prefix("mc") {
        key = format!("mac{rest}");
    }
    if let Some(rest) = key.strip_suffix("och") {
        key = format!("{rest}ok");
    }
    for (written, sounds) in SOUNDS {
        key = key.replace(written, sounds);
    }
    if key.len() > 3
        && let Some(rest) = key.strip_suffix('e')
        && !rest.ends_with(['a', 'e', 'i', 'o', 'u', 'y'])
    {
        key = rest.to_string();
    }
    let vowels = VOWELS.replace_all(&key, |run: &Captures| {
        if run[0].contains(['o', 'u', 'w']) {
            "o"
        } else if run[0].contains(['e', 'i', 'y']) {
            "i"
        } else {
            "a"
        }
    });
    let mut sounds: Vec<char> = vowels.chars().collect();
    sounds.dedup();
    sounds.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::{Block, read_dbf, sound};

    /// A dBASE III table of these columns and rows.
    fn dbf(columns: &[(&str, u8)], rows: &[&[&str]]) -> Vec<u8> {
        let head = 32 + 32 * columns.len() as u16 + 1;
        let size = 1 + columns.iter().map(|c| u16::from(c.1)).sum::<u16>();
        let mut data = vec![3, 126, 1, 1];
        data.extend((rows.len() as u32).to_le_bytes());
        data.extend(head.to_le_bytes());
        data.extend(size.to_le_bytes());
        data.resize(32, 0);
        for (name, width) in columns {
            let mut column = name.as_bytes().to_vec();
            column.resize(32, 0);
            column[11] = b'C';
            column[16] = *width;
            data.extend(column);
        }
        data.push(0x0d);
        for row in rows {
            data.extend(row[0].as_bytes());
            for (value, (_, width)) in row[1..].iter().zip(columns) {
                data.extend(format!("{value:<0$}", usize::from(*width)).as_bytes());
            }
        }
        data
    }

    const COLUMNS: [(&str, u8); 6] = [
        ("TLID", 10),
        ("FULLNAME", 30),
        ("LFROMHN", 12),
        ("LTOHN", 12),
        ("RFROMHN", 12),
        ("RTOHN", 12),
    ];

    #[test]
    fn a_table_of_address_ranges_gives_each_side_of_a_block() {
        let block = |direction: &str, name: &str, kind: &str, low, high| Block {
            name: name.to_string(),
            direction: direction.to_string(),
            kind: kind.to_string(),
            low,
            high,
        };
        let data = dbf(
            &COLUMNS,
            &[
                &[" ", "1", "N Larkmoor Ave", "1298", "1200", "1201", "1299"],
                &[" ", "2", "Copper Fen Rd", "", "", "10000", "10098"],
                &[" ", "3", "E 412th St N", "100", "198", "", ""],
                &["*", "4", "N Deleted St", "1", "99", "1", "99"],
                &[" ", "5", "", "1", "99", "", ""],
                &[" ", "6", "Loop", "12A", "98", "2", "8"],
            ],
        );
        assert_eq!(
            read_dbf(&data).unwrap(),
            [
                block("N", "Larkmoor", "Ave", 1200, 1298),
                block("N", "Larkmoor", "Ave", 1201, 1299),
                block("", "Copper Fen", "Rd", 10000, 10098),
                block("E", "412th", "St", 100, 198),
                block("", "Loop", "", 2, 8),
            ]
        );
    }

    #[test]
    fn a_file_that_is_no_such_table_is_refused() {
        let rows: &[&[&str]] = &[&[" ", "1", "N Larkmoor Ave", "1200", "1298", "", ""]];
        let whole = dbf(&COLUMNS, rows);
        assert_eq!(read_dbf(&whole).unwrap().len(), 1);
        for cut in 0..whole.len() {
            assert!(read_dbf(&whole[..cut]).is_err(), "cut at {cut}");
        }
        let error = read_dbf(&dbf(&COLUMNS[..2], &[&[" ", "1", "N Larkmoor Ave"]])).unwrap_err();
        assert!(error.contains("no column LFROMHN"), "{error}");
        let error = read_dbf(&dbf(&COLUMNS, &[])).unwrap_err();
        assert_eq!(error, "it holds no address ranges");
        assert!(read_dbf(b"PK\x03\x04 a zip, not the table in it").is_err());
        assert!(read_dbf(&[0; 64]).is_err());
    }

    #[test]
    fn names_that_sound_alike_get_one_key() {
        for (a, b) in [
            ("Larkmoor", "Larkmore"),
            ("Phelwick", "Fellwick"),
            ("McAllen", "Macallen"),
            ("Knoxbridge", "Noxbrije"),
            ("Whitmoor", "Witmore"),
        ] {
            assert_eq!(sound(a), sound(b), "{a}, {b}");
        }
        assert_ne!(sound("Larkmoor"), sound("Larkfen"));
    }
}
