use regex::Regex;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempFileGuard {
    path: PathBuf,
}

impl TempFileGuard {
    fn new(prefix: &str, ext: &str) -> PathBuf {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        std::env::temp_dir().join(format!("{prefix}_{pid}_{id}.{ext}"))
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentFormat {
    Pdf,
    Djvu,
}

#[derive(Debug, Clone)]
pub struct BookmarkEntry {
    pub level: usize,
    pub title: String,
    pub page: i64,
}

#[derive(Debug)]
struct DjvuNode {
    title: String,
    page: i64,
    children: Vec<DjvuNode>,
}

pub fn parse_outline(text: &str, offset: i64, base_level: usize) -> Result<Vec<BookmarkEntry>, String> {
    let re = Regex::new(r"^(.*?)(?:\s*(?:\.\s*){4,}|\s+)\s*(-?\d+)\s*$")
        .map_err(|e| format!("Regex error: {e}"))?;
    let ws_re = Regex::new(r"\s+").map_err(|e| format!("Whitespace regex error: {e}"))?;

    let mut entries = Vec::new();
    for raw_line in text.lines() {
        if raw_line.trim().is_empty() {
            continue;
        }

        let tabs = raw_line.chars().take_while(|&c| c == '\t').count();
        let cleaned = raw_line.trim();

        let caps = re
            .captures(cleaned)
            .ok_or_else(|| format!("Could not parse line: {cleaned:?}"))?;

        let raw_title = ws_re.replace_all(caps[1].trim(), " ");
        let escaped_title = raw_title.replace('"', "\\\"");
        let page: i64 = caps[2]
            .parse::<i64>()
            .map_err(|_| format!("Invalid page number in line: {cleaned:?}"))?
            + offset;

        entries.push(BookmarkEntry {
            level: base_level + tabs,
            title: escaped_title,
            page,
        });
    }

    if entries.is_empty() {
        return Err("Outline is empty.".to_string());
    }

    Ok(entries)
}

pub fn format_cpdf_outline(entries: &[BookmarkEntry]) -> String {
    let mut out = String::new();
    for entry in entries {
        out.push_str(&format!("{} \"{}\" {}\n", entry.level, entry.title, entry.page));
    }
    out
}

fn format_djvu_node(node: &DjvuNode, indent: usize) -> String {
    let pad = "  ".repeat(indent);
    if node.children.is_empty() {
        format!("{pad}(\"{}\" \"#{}\")", node.title, node.page)
    } else {
        let children_str = node
            .children
            .iter()
            .map(|child| format_djvu_node(child, indent + 1))
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "{pad}(\"{}\" \"#{}\"\n{children_str}\n{pad})",
            node.title, node.page
        )
    }
}

pub fn format_djvu_outline(entries: &[BookmarkEntry]) -> String {
    let mut stack: Vec<(usize, DjvuNode)> = Vec::new();
    let mut roots: Vec<DjvuNode> = Vec::new();

    for entry in entries {
        let node = DjvuNode {
            title: entry.title.clone(),
            page: entry.page,
            children: Vec::new(),
        };

        while let Some((top_level, _)) = stack.last() {
            if *top_level >= entry.level {
                let (_, finished) = stack.pop().unwrap();
                if let Some((_, parent)) = stack.last_mut() {
                    parent.children.push(finished);
                } else {
                    roots.push(finished);
                }
            } else {
                break;
            }
        }

        stack.push((entry.level, node));
    }

    while let Some((_, finished)) = stack.pop() {
        if let Some((_, parent)) = stack.last_mut() {
            parent.children.push(finished);
        } else {
            roots.push(finished);
        }
    }

    let body = roots
        .into_iter()
        .map(|root| format_djvu_node(&root, 1))
        .collect::<Vec<_>>()
        .join("\n");

    format!("(bookmarks\n{body}\n)\n")
}

pub fn generate_outline_preview(
    format: DocumentFormat,
    outline_text: &str,
    offset: i64,
    base_level: usize,
) -> Result<String, String> {
    let entries = parse_outline(outline_text, offset, base_level)?;
    let formatted = match format {
        DocumentFormat::Pdf => format_cpdf_outline(&entries),
        DocumentFormat::Djvu => format_djvu_outline(&entries),
    };
    Ok(formatted)
}

/// Unescapes a quoted string. Octal escapes (e.g. `\321\202` as printed by
/// djvused) are collected as raw bytes and decoded as UTF-8 at the end, so
/// Cyrillic and other non-ASCII text survives.
fn unescape_quoted_string(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b != b'\\' {
            out.push(b);
            i += 1;
            continue;
        }
        i += 1;
        match bytes.get(i).copied() {
            None => out.push(b'\\'),
            Some(b'n') | Some(b't') => {
                out.push(b' ');
                i += 1;
            }
            Some(b'r') => i += 1,
            Some(d) if (b'0'..=b'7').contains(&d) => {
                let mut val: u32 = 0;
                let mut n = 0;
                while n < 3 && i < bytes.len() && (b'0'..=b'7').contains(&bytes[i]) {
                    val = val * 8 + (bytes[i] - b'0') as u32;
                    i += 1;
                    n += 1;
                }
                out.push(val as u8);
            }
            Some(other) => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_tabulated_entries(entries: &[BookmarkEntry], offset: i64, base_level: usize) -> String {
    let mut out = String::new();
    for entry in entries {
        let tabs = entry.level.saturating_sub(base_level);
        let indent = "\t".repeat(tabs);
        let display_page = entry.page - offset;
        out.push_str(&format!("{indent}{} {}\n", entry.title, display_page));
    }
    out
}

pub fn parse_cpdf_bookmarks(stdout: &str) -> Result<Vec<BookmarkEntry>, String> {
    let mut entries = Vec::new();

    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        // cpdf -list-bookmarks format: <level> "<title>" <page> [open|close]
        let mut chars = line.char_indices().peekable();
        let level_start = chars.peek().map(|&(i, _)| i).unwrap_or(0);
        while let Some(&(i, c)) = chars.peek() {
            if c.is_ascii_digit() {
                chars.next();
            } else {
                let level_str = line[level_start..i].trim();
                let level: usize = level_str
                    .parse()
                    .map_err(|_| format!("Invalid bookmark level in cpdf output: {line:?}"))?;

                // Skip whitespace until opening quote
                while let Some(&(_, wc)) = chars.peek() {
                    if wc.is_whitespace() {
                        chars.next();
                    } else {
                        break;
                    }
                }

                let Some(&(_, '"')) = chars.peek() else {
                    return Err(format!("Expected quoted title in cpdf output: {line:?}"));
                };
                chars.next(); // consume opening '"'

                let title_start = chars.peek().map(|&(idx, _)| idx).unwrap_or(line.len());
                let mut title_end = line.len();
                let mut escaped = false;
                let mut found_closing = false;

                for (idx, c) in chars.by_ref() {
                    if escaped {
                        escaped = false;
                        continue;
                    }
                    if c == '\\' {
                        escaped = true;
                        continue;
                    }
                    if c == '"' {
                        title_end = idx;
                        found_closing = true;
                        break;
                    }
                }

                if !found_closing {
                    return Err(format!("Unterminated title in cpdf output: {line:?}"));
                }

                let title = unescape_quoted_string(&line[title_start..title_end]);
                let rest = line[title_end + 1..].trim();
                let page_token = rest
                    .split_whitespace()
                    .next()
                    .ok_or_else(|| format!("Missing page number in cpdf output: {line:?}"))?;
                let page: i64 = page_token
                    .parse()
                    .map_err(|_| format!("Invalid page number {page_token:?} in cpdf output: {line:?}"))?;

                entries.push(BookmarkEntry {
                    level,
                    title,
                    page,
                });
                break;
            }
        }
    }

    Ok(entries)
}

#[derive(Debug)]
enum SExprToken {
    LParen,
    RParen,
    Str(String),
    Atom(String),
}

fn tokenize_sexpr(input: &str) -> Result<Vec<SExprToken>, String> {
    let mut tokens = Vec::new();
    let mut chars = input.chars().peekable();

    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c == ';' {
            // Skip comment line if present
            while let Some(&nc) = chars.peek() {
                chars.next();
                if nc == '\n' {
                    break;
                }
            }
            continue;
        }
        if c == '(' {
            chars.next();
            tokens.push(SExprToken::LParen);
            continue;
        }
        if c == ')' {
            chars.next();
            tokens.push(SExprToken::RParen);
            continue;
        }
        if c == '"' {
            chars.next(); // consume '"'
            let mut raw = String::new();
            let mut escaped = false;
            let mut closed = false;
            while let Some(nc) = chars.next() {
                if escaped {
                    raw.push('\\');
                    raw.push(nc);
                    escaped = false;
                } else if nc == '\\' {
                    escaped = true;
                } else if nc == '"' {
                    closed = true;
                    break;
                } else {
                    raw.push(nc);
                }
            }
            if !closed {
                return Err("Unterminated quoted string in DjVu outline.".to_string());
            }
            tokens.push(SExprToken::Str(unescape_quoted_string(&raw)));
            continue;
        }

        let mut atom = String::new();
        while let Some(&nc) = chars.peek() {
            if nc.is_whitespace() || nc == '(' || nc == ')' || nc == '"' {
                break;
            }
            atom.push(nc);
            chars.next();
        }
        tokens.push(SExprToken::Atom(atom));
    }

    Ok(tokens)
}

fn parse_djvu_page(raw: &str) -> Result<i64, String> {
    let trimmed = raw.trim().trim_start_matches('#');
    if let Ok(n) = trimmed.parse::<i64>() {
        return Ok(n);
    }
    // Fallback: trailing digits, e.g. "p0005.djvu" -> 5
    let digits: String = trimmed
        .chars()
        .rev()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits
        .parse::<i64>()
        .map_err(|_| format!("Invalid DjVu bookmark target/page: {raw:?}"))
}

/// Parses ONE node starting at its '(' token, including its children and closing ')'.
fn parse_djvu_node(
    tokens: &[SExprToken],
    pos: &mut usize,
    depth: usize,
    out: &mut Vec<BookmarkEntry>,
) -> Result<(), String> {
    match tokens.get(*pos) {
        Some(SExprToken::LParen) => *pos += 1,
        other => return Err(format!("Expected '(' starting DjVu bookmark, got {other:?}")),
    }

    let title = match tokens.get(*pos) {
        Some(SExprToken::Str(s)) | Some(SExprToken::Atom(s)) => {
            *pos += 1;
            s.clone()
        }
        other => return Err(format!("Expected DjVu bookmark title, got {other:?}")),
    };

    let page = match tokens.get(*pos) {
        Some(SExprToken::Str(s)) | Some(SExprToken::Atom(s)) => {
            *pos += 1;
            parse_djvu_page(s)?
        }
        other => {
            return Err(format!(
                "Expected DjVu bookmark page for {title:?}, got {other:?}"
            ))
        }
    };

    out.push(BookmarkEntry {
        level: depth,
        title: title.clone(),
        page,
    });

    // Children: each is a full node
    while let Some(SExprToken::LParen) = tokens.get(*pos) {
        parse_djvu_node(tokens, pos, depth + 1, out)?;
    }

    match tokens.get(*pos) {
        Some(SExprToken::RParen) => {
            *pos += 1;
            Ok(())
        }
        other => Err(format!(
            "Expected ')' closing DjVu bookmark {title:?}, got {other:?}"
        )),
    }
}

/// Parses sibling nodes until ')' (consumed) or end of tokens.
fn parse_djvu_bookmark_list(
    tokens: &[SExprToken],
    pos: &mut usize,
    depth: usize,
    out: &mut Vec<BookmarkEntry>,
) -> Result<(), String> {
    while *pos < tokens.len() {
        match &tokens[*pos] {
            SExprToken::RParen => {
                *pos += 1;
                return Ok(());
            }
            SExprToken::LParen => parse_djvu_node(tokens, pos, depth, out)?,
            other => return Err(format!("Unexpected token {other:?} in DjVu outline.")),
        }
    }
    Ok(())
}

pub fn parse_djvu_bookmarks(stdout: &str) -> Result<Vec<BookmarkEntry>, String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let tokens = tokenize_sexpr(trimmed)?;
    if tokens.is_empty() {
        return Ok(Vec::new());
    }

    let mut pos = 0;
    let mut entries = Vec::new();

    if matches!(tokens.first(), Some(SExprToken::LParen))
        && matches!(tokens.get(1), Some(SExprToken::Atom(a)) if a == "bookmarks")
    {
        pos += 2; // consume '(' and "bookmarks"
        parse_djvu_bookmark_list(&tokens, &mut pos, 0, &mut entries)?;
    } else {
        parse_djvu_bookmark_list(&tokens, &mut pos, 0, &mut entries)?;
    }

    Ok(entries)
}

pub fn extract_tabulated_bookmarks(
    format: DocumentFormat,
    input_doc: &Path,
    offset: i64,
    base_level: usize,
) -> Result<String, String> {
    let entries = match format {
        DocumentFormat::Pdf => {
            let output = Command::new("cpdf")
                .args([
                    "-utf8",
                    "-list-bookmarks",
                    input_doc.to_str().ok_or("Invalid input PDF path")?,
                ])
                .output()
                .map_err(|e| format!("Failed to execute cpdf: {e}"))?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(format!("cpdf failed ({}): {}", output.status, stderr.trim()));
            }

            let stdout = String::from_utf8_lossy(&output.stdout);
            parse_cpdf_bookmarks(&stdout)?
        }
        DocumentFormat::Djvu => {
            let output = Command::new("djvused")
                .arg(input_doc)
                .args(["-e", "print-outline"])
                .output()
                .map_err(|e| format!("Failed to execute djvused: {e}"))?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(format!(
                    "djvused failed ({}): {}",
                    output.status,
                    stderr.trim()
                ));
            }

            let stdout = String::from_utf8_lossy(&output.stdout);
            parse_djvu_bookmarks(&stdout)?
        }
    };

    if entries.is_empty() {
        return Err("No bookmarks found in document.".to_string());
    }

    Ok(format_tabulated_entries(&entries, offset, base_level))
}

pub fn apply_formatted_bookmarks(
    format: DocumentFormat,
    formatted_outline: &str,
    input_doc: &Path,
    output_doc: &Path,
    open_to_level: i64,
) -> Result<String, String> {
    if let Some(parent) = output_doc.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create output directory: {e}"))?;
    }

    let outline_path = TempFileGuard::new("outliner_bookmarks", "txt");
    let _outline_guard = TempFileGuard {
        path: outline_path.clone(),
    };

    fs::write(&outline_path, formatted_outline)
        .map_err(|e| format!("Failed to write temporary outline file: {e}"))?;

    match format {
        DocumentFormat::Pdf => {
            let same_file = input_doc == output_doc;
            let temp_pdf_path = TempFileGuard::new("outliner_pdf", "pdf");
            let _pdf_guard = TempFileGuard {
                path: temp_pdf_path.clone(),
            };

            let target_pdf = if same_file { &temp_pdf_path } else { output_doc };

            let output = Command::new("cpdf")
                .args([
                    "-utf8",
                    "-add-bookmarks",
                    outline_path.to_str().ok_or("Invalid outline path")?,
                    input_doc.to_str().ok_or("Invalid input PDF path")?,
                    "AND",
                    "-bookmarks-open-to-level",
                    &open_to_level.to_string(),
                    "-o",
                    target_pdf.to_str().ok_or("Invalid output PDF path")?,
                ])
                .output()
                .map_err(|e| format!("Failed to execute cpdf: {e}"))?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(format!("cpdf failed ({}): {}", output.status, stderr.trim()));
            }

            if same_file {
                fs::copy(&temp_pdf_path, output_doc)
                    .map_err(|e| format!("Failed to update output PDF: {e}"))?;
            }

            Ok(format!("Wrote PDF bookmarks to {}", output_doc.display()))
        }
        DocumentFormat::Djvu => {
            if input_doc != output_doc {
                fs::copy(input_doc, output_doc)
                    .map_err(|e| format!("Failed to copy DjVu to output path: {e}"))?;
            }

            let expr = format!(
                "set-outline {}",
                outline_path.to_str().ok_or("Invalid outline path")?
            );
            let output = Command::new("djvused")
                .arg(output_doc)
                .args(["-e", &expr, "-s"])
                .output()
                .map_err(|e| format!("Failed to execute djvused: {e}"))?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(format!(
                    "djvused failed ({}): {}",
                    output.status,
                    stderr.trim()
                ));
            }
            Ok(format!("Applied DjVu bookmarks to {}", output_doc.display()))
        }
    }
}
