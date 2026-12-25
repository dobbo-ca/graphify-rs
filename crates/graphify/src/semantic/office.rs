//! The text of a `.docx` or `.xlsx` for the semantic stage (upstream `docx_to_markdown`,
//! `xlsx_to_markdown`): a zip reader over `deflate` with upstream's `_zip_within_caps` limits,
//! and a walk of the XML parts.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;

use gostd::strings::trim_space;
use gostd::xml::{Attr, Token, raw_token_stream};

use super::MAX_NOTE_BYTES;
use crate::detect::go_lossy;

/// Upstream `_OFFICE_MAX_RAW_BYTES`.
pub(crate) const MAX_OFFICE_BYTES: u64 = 50 * 1024 * 1024;
/// Upstream `_OFFICE_MAX_DECOMPRESSED_BYTES`.
const MAX_DECOMPRESSED: u64 = 512 * 1024 * 1024;
/// Upstream `_OFFICE_MAX_COMPRESSION_RATIO`.
const MAX_RATIO: u64 = 200;
// ponytail: one part is inflated whole, so it is capped well under upstream's total.
const MAX_PART: u64 = 32 * 1024 * 1024;
/// The most attributes of one element; a token holds them all.
const MAX_ATTRS: usize = 1024;

struct Entry {
    method: u16,
    packed: usize,
    offset: usize,
}

struct Zip<'a> {
    data: &'a [u8],
    entries: HashMap<&'a [u8], Entry>,
    /// Packed bytes still allowed, over all parts read: the file's size. A part may be named
    /// many times, or share its bytes with another, and inflate to nothing.
    packed_left: usize,
    /// Decompressed bytes still allowed, over all parts read.
    budget: u64,
}

fn u16_at(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

impl<'a> Zip<'a> {
    /// `None` for a file that is not a zip (ZIP64 included: no office file under 50 MiB needs
    /// it) or whose declared sizes are over the caps.
    fn open(data: &'a [u8]) -> Option<Zip<'a>> {
        let last = data.len().checked_sub(22)?;
        let end = (last.saturating_sub(0xFFFF)..=last)
            .rev()
            .find(|&i| data[i..].starts_with(b"PK\x05\x06"))?;
        let mut at = u32_at(data, end + 16)? as usize;
        let mut entries = HashMap::new();
        let (mut packed_sum, mut size_sum) = (0u64, 0u64);
        for _ in 0..u16_at(data, end + 10)? {
            if !data.get(at..)?.starts_with(b"PK\x01\x02") {
                return None;
            }
            let packed = u32_at(data, at + 20)?;
            let size = u32_at(data, at + 24)?;
            let name_len = usize::from(u16_at(data, at + 28)?);
            packed_sum += u64::from(packed);
            size_sum += u64::from(size);
            entries.insert(
                data.get(at + 46..at + 46 + name_len)?,
                Entry {
                    method: u16_at(data, at + 10)?,
                    packed: packed as usize,
                    offset: u32_at(data, at + 42)? as usize,
                },
            );
            at += 46
                + name_len
                + usize::from(u16_at(data, at + 30)?)
                + usize::from(u16_at(data, at + 32)?);
        }
        if size_sum > MAX_DECOMPRESSED || size_sum / packed_sum.max(1) > MAX_RATIO {
            return None;
        }
        Some(Zip {
            data,
            entries,
            packed_left: data.len(),
            budget: MAX_DECOMPRESSED,
        })
    }

    /// The bytes of part `name`. The declared size is not trusted: the output is capped.
    fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        let e = self.entries.get(name.as_bytes())?;
        let head = self.data.get(e.offset..)?;
        if !head.starts_with(b"PK\x03\x04") {
            return None;
        }
        let start = 30 + usize::from(u16_at(head, 26)?) + usize::from(u16_at(head, 28)?);
        let packed = head.get(start..start.checked_add(e.packed)?)?;
        self.packed_left = self.packed_left.checked_sub(packed.len())?;
        let cap = self.budget.min(MAX_PART) as usize;
        let out = match e.method {
            0 if packed.len() <= cap => packed.to_vec(),
            8 => {
                let limits = deflate::Limits {
                    max_output: cap,
                    max_alloc: 2 * cap,
                };
                deflate::decode(packed, &limits, &AtomicBool::new(false)).ok()?
            }
            _ => return None,
        };
        self.budget -= out.len() as u64;
        Some(out)
    }

    fn has(&self, name: &str) -> bool {
        self.entries.contains_key(name.as_bytes())
    }

    /// Calls `f` on each token of part `name`.
    fn xml(&mut self, name: &str, f: impl FnMut(Token) -> Option<()>) -> Option<()> {
        walk(&self.read(name)?, f)
    }

    /// The relationships of the part that `rels` belongs to: (id, type, part name). A target is
    /// relative to `base`, or absolute in the package.
    fn rels(&mut self, rels: &str, base: &str) -> Option<Vec<(String, String, String)>> {
        // `base` is copied into every part name, so the names are capped in total.
        let (mut all, mut names) = (Vec::new(), 0u64);
        self.xml(rels, |t| {
            if let Token::StartElement { attr: a, .. } = t
                && let Some(target) = attr(&a, "Target")
            {
                let part = match target.strip_prefix('/') {
                    Some(abs) => abs.to_string(),
                    None => format!("{base}{target}"),
                };
                names += part.len() as u64;
                if names > MAX_PART {
                    return None;
                }
                let of = |name| attr(&a, name).unwrap_or("").to_string();
                all.push((of("Id"), of("Type"), part));
            }
            Some(())
        })?;
        Some(all)
    }

    /// The main part, as `_rels/.rels` names it (Word Online writes `word/document2.xml`).
    fn main_part(&mut self, fallback: &str) -> String {
        self.rels("_rels/.rels", "")
            .and_then(|r| {
                r.into_iter()
                    .find(|(_, kind, _)| kind.ends_with("/officeDocument"))
            })
            .map_or_else(|| fallback.to_string(), |(_, _, part)| part)
    }
}

/// The tokens of `data` one at a time, names untranslated: namespace translation copies the URI
/// into every name, so memory would grow with its length times the element count. `None` when
/// the XML is malformed or ends inside an element.
fn walk(data: &[u8], mut f: impl FnMut(Token) -> Option<()>) -> Option<()> {
    let mut depth = 0usize;
    for t in raw_token_stream(data, MAX_ATTRS) {
        let t = t.ok()?;
        match t {
            Token::StartElement { .. } => depth += 1,
            Token::EndElement { .. } => depth = depth.checked_sub(1)?,
            _ => {}
        }
        f(t)?;
    }
    (depth == 0).then_some(())
}

fn attr<'a>(attrs: &'a [Attr], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|a| a.name.local == name)
        .map(|a| a.value.as_str())
}

/// Appends `s` unless `out` would pass the note limit, which skips the whole document.
fn push(out: &mut String, s: &str) -> Option<()> {
    (out.len() + s.len() <= MAX_NOTE_BYTES).then(|| out.push_str(s))
}

/// Paragraphs as lines, headings and list items marked, table cells ending in ` |`.
fn docx(zip: &mut Zip<'_>) -> Option<String> {
    let mut out = String::new();
    // Depth inside an element whose text is not part of the document as it reads.
    let (mut skip, mut in_t) = (0u32, false);
    // Inside the old properties of a tracked formatting change.
    let mut old_style = false;
    let (mut mark, mut line) = ("", String::new());
    let main = zip.main_part("word/document.xml");
    zip.xml(&main, |t| {
        match t {
            Token::StartElement { name, attr: a } => match name.local.as_str() {
                "del" | "moveFrom" | "rt" | "Fallback" => skip += 1,
                "pPrChange" => old_style = true,
                "t" => in_t = true,
                "tab" | "ptab" | "br" | "cr" if skip == 0 => push(&mut line, " ")?,
                "noBreakHyphen" if skip == 0 => push(&mut line, "-")?,
                "pStyle" if !old_style => {
                    let style = attr(&a, "val").unwrap_or("");
                    mark = match style {
                        "Heading1" => "# ",
                        "Heading2" => "## ",
                        "Heading3" => "### ",
                        _ if style.starts_with("List") => "- ",
                        _ => "",
                    };
                }
                _ => {}
            },
            Token::EndElement { name } => match name.local.as_str() {
                "del" | "moveFrom" | "rt" | "Fallback" => skip = skip.saturating_sub(1),
                "pPrChange" => old_style = false,
                "t" => in_t = false,
                "p" => {
                    if !trim_space(&line).is_empty() {
                        push(&mut out, mark)?;
                        push(&mut out, trim_space(&line))?;
                        push(&mut out, "\n")?;
                    }
                    mark = "";
                    line.clear();
                }
                "tc" => push(&mut out, "|\n")?,
                _ => {}
            },
            Token::CharData(c) if in_t && skip == 0 => push(&mut line, &go_lossy(&c))?,
            _ => {}
        }
        Some(())
    })?;
    Some(out)
}

/// The shared strings, one per `si`, phonetic guides left out.
fn shared_strings(zip: &mut Zip<'_>, part: &str) -> Option<Vec<String>> {
    let mut all = Vec::new();
    let (mut in_t, mut phonetic, mut cur) = (false, false, String::new());
    zip.xml(part, |t| {
        match t {
            Token::StartElement { name, .. } => match name.local.as_str() {
                "t" => in_t = true,
                "rPh" => phonetic = true,
                _ => {}
            },
            Token::EndElement { name } => match name.local.as_str() {
                "t" => in_t = false,
                "rPh" => phonetic = false,
                "si" => all.push(std::mem::take(&mut cur)),
                _ => {}
            },
            Token::CharData(c) if in_t && !phonetic => cur.push_str(&go_lossy(&c)),
            _ => {}
        }
        Some(())
    })?;
    Some(all)
}

/// Each sheet under its name, one line of `|`-separated cells per row. Values are the stored
/// ones (a date is its serial number).
fn xlsx(zip: &mut Zip<'_>) -> Option<String> {
    let book = zip.main_part("xl/workbook.xml");
    let (dir, file) = book.split_at(book.rfind('/').map_or(0, |i| i + 1));
    let mut shared = format!("{dir}sharedStrings.xml");
    let mut targets = HashMap::new();
    for (id, kind, part) in zip.rels(&format!("{dir}_rels/{file}.rels"), dir)? {
        if kind.ends_with("/sharedStrings") {
            shared = part.clone();
        }
        targets.insert(id, part);
    }
    // A workbook may have none; one that cannot be read would silently drop every string cell.
    let strings = if zip.has(&shared) {
        shared_strings(zip, &shared)?
    } else {
        Vec::new()
    };
    let mut sheets: Vec<(String, String)> = Vec::new();
    zip.xml(&book, |t| {
        if let Token::StartElement { name, attr: a } = t
            && name.local == "sheet"
            && let Some(part) = a
                .iter()
                // `r:id`, under whatever prefix.
                .find(|a| a.name.local == "id" && !a.name.space.is_empty())
                .and_then(|a| targets.remove(&a.value))
        {
            let sheet = attr(&a, "name").unwrap_or("");
            sheets.push((sheet.to_string(), part));
        }
        Some(())
    })?;
    let mut out = String::new();
    // A real workbook names each sheet part once.
    let mut read = HashSet::new();
    for (sheet, part) in sheets {
        if !read.insert(part.clone()) {
            continue;
        }
        let (mut kind, mut in_value, mut cell) = (String::new(), false, String::new());
        let mut row: Vec<String> = Vec::new();
        let (mut row_len, mut headed) = (0, false);
        zip.xml(&part, |t| {
            match t {
                Token::StartElement { name, attr: a } => match name.local.as_str() {
                    "c" => kind = attr(&a, "t").unwrap_or("").to_string(),
                    "v" | "t" => in_value = true,
                    _ => {}
                },
                Token::EndElement { name } => match name.local.as_str() {
                    "v" | "t" => in_value = false,
                    "c" => {
                        let value = std::mem::take(&mut cell);
                        let value = if kind == "s" {
                            value
                                .parse::<usize>()
                                .ok()
                                .and_then(|i| strings.get(i))
                                .map_or("", String::as_str)
                        } else {
                            &value
                        };
                        if !value.is_empty() {
                            // Bounded here too: many cells may name one long shared string.
                            row_len += value.len();
                            if row_len > MAX_NOTE_BYTES {
                                return None;
                            }
                            row.push(value.to_string());
                        }
                    }
                    "row" => {
                        if !row.is_empty() {
                            // A sheet with no cells is left out, as upstream does.
                            if !headed {
                                push(&mut out, "## Sheet: ")?;
                                push(&mut out, &sheet)?;
                                push(&mut out, "\n")?;
                                headed = true;
                            }
                            push(&mut out, &row.join(" | "))?;
                            push(&mut out, "\n")?;
                        }
                        row.clear();
                        row_len = 0;
                    }
                    _ => {}
                },
                Token::CharData(c) if in_value => cell.push_str(&go_lossy(&c)),
                _ => {}
            }
            Some(())
        })?;
    }
    Some(out)
}

/// The text of the office file `data` (`.xlsx` when `sheets`, else `.docx`). `None` when it
/// cannot be read, is over a cap, has no text, or its text is over the note limit.
pub(crate) fn office_text(data: &[u8], sheets: bool) -> Option<String> {
    let mut zip = Zip::open(data)?;
    let text = if sheets {
        xlsx(&mut zip)
    } else {
        docx(&mut zip)
    }?;
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    // A workbook may name one part millions of times, and empty deflate blocks cost time but no
    // output.
    #[test]
    fn test_office_packed_bytes_are_capped_at_the_file_size() {
        let mut packed = [0, 0, 0, 0xFF, 0xFF].repeat(100);
        packed.extend([1, 0, 0, 0xFF, 0xFF]);
        let mut data = b"PK\x03\x04".to_vec();
        data.resize(30, 0);
        data.extend(&packed);
        let entry = Entry {
            method: 8,
            packed: packed.len(),
            offset: 0,
        };
        let mut zip = Zip {
            data: &data,
            entries: HashMap::from([(b"s".as_slice(), entry)]),
            packed_left: data.len(),
            budget: 1000,
        };
        assert_eq!(zip.read("s"), Some(Vec::new()));
        assert_eq!(zip.read("s"), None);
    }

    #[test]
    fn test_office_xml_attributes_are_capped() {
        let tag = |n: usize| format!("<r{}/>", r#" a="""#.repeat(n));
        assert_eq!(walk(tag(MAX_ATTRS).as_bytes(), |_| Some(())), Some(()));
        assert_eq!(walk(tag(MAX_ATTRS + 1).as_bytes(), |_| Some(())), None);
    }

    // Translated names would each hold a copy of the namespace URI (quadratic memory).
    #[test]
    fn test_office_xml_names_are_not_namespace_translated() {
        let mut spaces = Vec::new();
        let got = walk(br#"<r xmlns="urn:long"><a/></r>"#, |t| {
            if let Token::StartElement { name, .. } = t {
                spaces.push(name.space);
            }
            Some(())
        });
        assert_eq!((got, spaces), (Some(()), vec![String::new(); 2]));
        assert_eq!(walk(b"<r><a/>", |_| Some(())), None);
    }
}
