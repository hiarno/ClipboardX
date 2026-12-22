//! Layout-aware OCR post-processing shared across all platforms and backends.
//!
//! Converts normalized [`OcrTextBlock`] detections into clean, copy-ready text with:
//! - Multi-column vertical-gutter splitting (reading left column before right column).
//! - Visual line grouping with CJK-aware inline spacing (no spurious spaces between Chinese
//!   characters or Chinese punctuation; tab separation for wide tabular gaps).
//! - Indentation preservation in [`OcrLayoutMode::PreserveLines`] mode.
//! - Smart wrapped-paragraph merging and paragraph break detection in
//!   [`OcrLayoutMode::SmartParagraph`] mode.

use cbx_model::{OcrLayoutMode, OcrNormalizedRect, OcrTextBlock};

/// Returns `true` when `ch` is a CJK ideograph or full-width East Asian script character.
fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3040..=0x30FF // Hiragana & Katakana
            | 0x3400..=0x4DBF // CJK Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0xAC00..=0xD7AF // Hangul Syllables
            | 0x20000..=0x2A6DF // CJK Extension B
    )
}

/// Returns `true` when `ch` is a CJK/full-width punctuation mark that should not have spaces
/// inserted adjacent to it.
fn is_cjk_punctuation(ch: char) -> bool {
    matches!(
        ch,
        '，' | '。'
            | '！'
            | '？'
            | '；'
            | '：'
            | '、'
            | '（'
            | '）'
            | '【'
            | '】'
            | '《'
            | '》'
            | '「'
            | '」'
            | '『'
            | '』'
            | '“'
            | '”'
            | '‘'
            | '’'
            | '—'
            | '…'
            | '·'
    )
}

/// Returns `true` when `line` ends with strong sentence/clause-terminating punctuation.
fn ends_with_terminal_punctuation(line: &str) -> bool {
    let Some(last) = line.trim_end().chars().last() else {
        return false;
    };
    matches!(
        last,
        '。' | '！' | '？' | '；' | '：' | '.' | '!' | '?' | ';' | ':' | '…'
    )
}

/// Returns `true` when `line` begins like a bullet point, numbered list item, or code/heading marker.
fn starts_like_list_or_heading(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.is_empty() {
        return false;
    }
    let first_prefixes = [
        "- ", "* ", "• ", "· ", "▪ ", "▸ ", "# ", "## ", "### ", "> ", "//", "/*",
    ];
    if first_prefixes.iter().any(|p| trimmed.starts_with(p)) {
        return true;
    }
    // Numbered list such as "1. ", "12) ", "(1) ", "（1）", "1、"
    let mut chars = trimmed.chars().peekable();
    if matches!(chars.peek(), Some('(' | '（')) {
        chars.next();
    }
    let mut digits = 0usize;
    while matches!(chars.peek(), Some(c) if c.is_ascii_digit()) {
        digits += 1;
        chars.next();
    }
    if digits > 0 && digits <= 3 {
        return matches!(chars.peek(), Some('.' | ')' | '）' | '、' | ':'));
    }
    false
}

/// Joins `left` and `right` fragments cleanly without introducing spurious spaces between
/// adjacent CJK characters or around CJK punctuation.
pub fn join_inline_fragments(left: &str, right: &str) -> String {
    let l = left.trim_end();
    let r = right.trim_start();
    if l.is_empty() {
        return r.to_owned();
    }
    if r.is_empty() {
        return l.to_owned();
    }
    let Some(last_l) = l.chars().last() else {
        return r.to_owned();
    };
    let Some(first_r) = r.chars().next() else {
        return l.to_owned();
    };

    // Handle English soft-hyphenated word wrap (e.g. "imple-" + "mentation").
    if last_l == '-' && first_r.is_ascii_alphabetic() {
        let mut out = String::with_capacity(l.len() + r.len());
        out.push_str(&l[..l.len().saturating_sub(1)]);
        out.push_str(r);
        return out;
    }

    let no_space = (is_cjk_char(last_l) && is_cjk_char(first_r))
        || is_cjk_punctuation(last_l)
        || is_cjk_punctuation(first_r)
        || matches!(first_r, ',' | '.' | ';' | ':' | '!' | '?' | ')' | ']' | '}')
        || matches!(last_l, '(' | '[' | '{' | '/' | '\\');

    let mut out = String::with_capacity(l.len() + r.len() + 1);
    out.push_str(l);
    if !no_space {
        out.push(' ');
    }
    out.push_str(r);
    out
}

#[derive(Debug, Clone)]
struct VisualRow<'a> {
    avg_mid_y: f32,
    top: f32,
    bottom: f32,
    left: f32,
    right: f32,
    max_height: f32,
    parts: Vec<&'a OcrTextBlock>,
}

/// Attempts to find a clean vertical gutter separating a two-column layout.
///
/// Returns `Some(split_x)` when at least two blocks sit cleanly on each side of a wide empty
/// vertical band (`>= 0.045` normalized width) with overlapping vertical spans, and no block
/// straddles the gutter.
fn find_column_split_x(blocks: &[&OcrTextBlock]) -> Option<f32> {
    if blocks.len() < 4 {
        return None;
    }

    // Collect candidate gutter intervals between sorted right edges and subsequent left edges.
    let mut edges: Vec<(f32, f32)> = blocks
        .iter()
        .map(|b| (b.bounds.x, b.bounds.right()))
        .collect();
    edges.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut best_split: Option<(f32, f32)> = None;
    let mut running_max_right = edges[0].1;

    for &(next_left, next_right) in &edges[1..] {
        let gap = next_left - running_max_right;
        if gap >= 0.045 {
            let split_x = running_max_right + gap * 0.5;
            let mut left_count = 0usize;
            let mut right_count = 0usize;
            let mut left_min_y = f32::MAX;
            let mut left_max_y = f32::MIN;
            let mut right_min_y = f32::MAX;
            let mut right_max_y = f32::MIN;
            let mut straddles = false;

            for b in blocks {
                if b.bounds.right() <= split_x {
                    left_count += 1;
                    left_min_y = left_min_y.min(b.bounds.y);
                    left_max_y = left_max_y.max(b.bounds.bottom());
                } else if b.bounds.x >= split_x {
                    right_count += 1;
                    right_min_y = right_min_y.min(b.bounds.y);
                    right_max_y = right_max_y.max(b.bounds.bottom());
                } else {
                    straddles = true;
                    break;
                }
            }

            if !straddles && left_count >= 2 && right_count >= 2 {
                let overlap = left_max_y.min(right_max_y) - left_min_y.max(right_min_y);
                let union = left_max_y.max(right_max_y) - left_min_y.min(right_min_y);
                if union > f32::EPSILON && overlap / union >= 0.25 {
                    let is_wider = best_split.is_none_or(|(_, best_gap)| gap > best_gap);
                    if is_wider {
                        best_split = Some((split_x, gap));
                    }
                }
            }
        }
        if next_right > running_max_right {
            running_max_right = next_right;
        }
    }

    best_split.map(|(x, _)| x)
}

fn group_into_visual_rows<'a>(blocks: &[&'a OcrTextBlock]) -> Vec<VisualRow<'a>> {
    let mut sorted: Vec<&OcrTextBlock> = blocks.to_vec();
    sorted.sort_by(|a, b| {
        a.bounds
            .mid_y()
            .total_cmp(&b.bounds.mid_y())
            .then_with(|| a.bounds.x.total_cmp(&b.bounds.x))
    });

    let mut rows: Vec<VisualRow<'_>> = Vec::new();
    for blk in sorted {
        let mut placed = false;
        for row in &mut rows {
            let tol = (row.max_height.max(blk.bounds.height) * 0.55).max(0.012);
            if (row.avg_mid_y - blk.bounds.mid_y()).abs() <= tol {
                let n = row.parts.len() as f32;
                row.avg_mid_y = (row.avg_mid_y * n + blk.bounds.mid_y()) / (n + 1.0);
                row.top = row.top.min(blk.bounds.y);
                row.bottom = row.bottom.max(blk.bounds.bottom());
                row.left = row.left.min(blk.bounds.x);
                row.right = row.right.max(blk.bounds.right());
                row.max_height = row.max_height.max(blk.bounds.height);
                row.parts.push(blk);
                placed = true;
                break;
            }
        }
        if !placed {
            rows.push(VisualRow {
                avg_mid_y: blk.bounds.mid_y(),
                top: blk.bounds.y,
                bottom: blk.bounds.bottom(),
                left: blk.bounds.x,
                right: blk.bounds.right(),
                max_height: blk.bounds.height,
                parts: vec![blk],
            });
        }
    }

    rows.sort_by(|a, b| a.avg_mid_y.total_cmp(&b.avg_mid_y));
    for row in &mut rows {
        row.parts.sort_by(|a, b| a.bounds.x.total_cmp(&b.bounds.x));
    }
    rows
}

fn estimate_char_width(row: &VisualRow<'_>) -> f32 {
    let mut total_w = 0.0f32;
    let mut total_chars = 0usize;
    for part in &row.parts {
        let count = part.text.trim().chars().count();
        if count > 0 {
            total_w += part.bounds.width;
            total_chars += count;
        }
    }
    if total_chars > 0 {
        (total_w / total_chars as f32).max(0.004)
    } else {
        (row.max_height * 0.55).max(0.004)
    }
}

fn render_visual_row_text(row: &VisualRow<'_>) -> String {
    let char_w = estimate_char_width(row);
    let mut acc = String::new();
    let mut prev_right: Option<f32> = None;

    for part in &row.parts {
        let text = part.text.trim();
        if text.is_empty() {
            continue;
        }
        if acc.is_empty() {
            acc.push_str(text);
        } else if let Some(pr) = prev_right {
            let gap = (part.bounds.x - pr).max(0.0);
            if gap > char_w * 2.8 {
                acc.push('\t');
                acc.push_str(text);
            } else {
                acc = join_inline_fragments(&acc, text);
            }
        }
        prev_right = Some(part.bounds.right());
    }
    acc
}

fn format_column(blocks: &[&OcrTextBlock], mode: OcrLayoutMode) -> String {
    let rows = group_into_visual_rows(blocks);
    if rows.is_empty() {
        return String::new();
    }

    let rendered: Vec<(String, &VisualRow<'_>)> = rows
        .iter()
        .filter_map(|row| {
            let text = render_visual_row_text(row);
            (!text.is_empty()).then_some((text, row))
        })
        .collect();
    if rendered.is_empty() {
        return String::new();
    }

    match mode {
        OcrLayoutMode::PreserveLines => {
            let base_x = rendered
                .iter()
                .map(|(_, r)| r.left)
                .fold(f32::MAX, f32::min);
            let mut out_lines = Vec::with_capacity(rendered.len());
            for (text, row) in rendered {
                let char_w = estimate_char_width(row);
                let indent_px = (row.left - base_x).max(0.0);
                let spaces = if indent_px > char_w * 1.4 {
                    ((indent_px / char_w).round() as usize).min(16)
                } else {
                    0
                };
                if spaces > 0 {
                    let mut line = String::with_capacity(spaces + text.len());
                    for _ in 0..spaces {
                        line.push(' ');
                    }
                    line.push_str(&text);
                    out_lines.push(line);
                } else {
                    out_lines.push(text);
                }
            }
            out_lines.join("\n")
        }
        OcrLayoutMode::SmartParagraph => {
            let col_left = rendered
                .iter()
                .map(|(_, r)| r.left)
                .fold(f32::MAX, f32::min);
            let col_right = rendered
                .iter()
                .map(|(_, r)| r.right)
                .fold(f32::MIN, f32::max);
            let col_width = (col_right - col_left).max(0.05);

            let mut out = String::new();
            for (idx, (text, row)) in rendered.iter().enumerate() {
                if idx == 0 {
                    out.push_str(text);
                    continue;
                }
                let (prev_text, prev_row) = &rendered[idx - 1];
                let avg_h = ((prev_row.max_height + row.max_height) * 0.5).max(0.01);
                let gap_y = (row.top - prev_row.bottom).max(0.0);
                let prev_reached_margin = (col_right - prev_row.right) <= col_width * 0.22;
                let next_indented = (row.left - prev_row.left) > avg_h * 1.2;
                let is_tabular = prev_text.contains('\t') || text.contains('\t');

                let should_merge = !is_tabular
                    && gap_y <= avg_h * 0.85
                    && prev_reached_margin
                    && !ends_with_terminal_punctuation(prev_text)
                    && !starts_like_list_or_heading(text)
                    && !next_indented;

                if should_merge {
                    out = join_inline_fragments(&out, text);
                } else if gap_y > avg_h * 1.35 {
                    out.push_str("\n\n");
                    out.push_str(text);
                } else {
                    out.push('\n');
                    out.push_str(text);
                }
            }
            out
        }
    }
}

/// Orders `blocks` in natural reading order (left-to-right column by column, top-to-bottom per
/// column, left-to-right per visual row) and returns their indices in `blocks`.
pub fn sort_ocr_block_indices(blocks: &[OcrTextBlock]) -> Vec<usize> {
    let valid: Vec<(usize, &OcrTextBlock)> = blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| !b.text.trim().is_empty())
        .collect();
    if valid.is_empty() {
        return Vec::new();
    }

    let refs: Vec<&OcrTextBlock> = valid.iter().map(|(_, b)| *b).collect();
    if let Some(split_x) = find_column_split_x(&refs) {
        let mut left_indices: Vec<(usize, &OcrTextBlock)> = valid
            .iter()
            .copied()
            .filter(|(_, b)| b.bounds.right() <= split_x)
            .collect();
        let mut right_indices: Vec<(usize, &OcrTextBlock)> = valid
            .iter()
            .copied()
            .filter(|(_, b)| b.bounds.x >= split_x)
            .collect();
        sort_single_column_indexed(&mut left_indices);
        sort_single_column_indexed(&mut right_indices);
        left_indices
            .into_iter()
            .chain(right_indices)
            .map(|(i, _)| i)
            .collect()
    } else {
        let mut all = valid;
        sort_single_column_indexed(&mut all);
        all.into_iter().map(|(i, _)| i).collect()
    }
}

fn sort_single_column_indexed(items: &mut [(usize, &OcrTextBlock)]) {
    items.sort_by(|(_, a), (_, b)| {
        let tol = (a.bounds.height.max(b.bounds.height) * 0.55).max(0.012);
        if (a.bounds.mid_y() - b.bounds.mid_y()).abs() <= tol {
            a.bounds.x.total_cmp(&b.bounds.x)
        } else {
            a.bounds.mid_y().total_cmp(&b.bounds.mid_y())
        }
    });
}

/// Formats recognized [`OcrTextBlock`] items according to `mode`, applying multi-column
/// segmentation, CJK-aware inline joining, indentation preservation, and paragraph merging.
pub fn format_ocr_blocks(blocks: &[OcrTextBlock], mode: OcrLayoutMode) -> String {
    let valid: Vec<&OcrTextBlock> = blocks
        .iter()
        .filter(|b| !b.text.trim().is_empty())
        .collect();
    if valid.is_empty() {
        return String::new();
    }

    if let Some(split_x) = find_column_split_x(&valid) {
        let left: Vec<&OcrTextBlock> = valid
            .iter()
            .copied()
            .filter(|b| b.bounds.right() <= split_x)
            .collect();
        let right: Vec<&OcrTextBlock> = valid
            .iter()
            .copied()
            .filter(|b| b.bounds.x >= split_x)
            .collect();
        let left_text = format_column(&left, mode);
        let right_text = format_column(&right, mode);
        match (left_text.is_empty(), right_text.is_empty()) {
            (false, false) => format!("{left_text}\n\n{right_text}"),
            (false, true) => left_text,
            (true, false) => right_text,
            (true, true) => String::new(),
        }
    } else {
        format_column(&valid, mode)
    }
}

/// Helper to construct a normalized top-left [`OcrTextBlock`] from Apple Vision's bottom-left
/// normalized bounding box.
pub fn ocr_block_from_bottom_left(
    text: String,
    x: f64,
    y_bottom_left: f64,
    width: f64,
    height: f64,
    confidence: f32,
) -> OcrTextBlock {
    let top_y = (1.0 - (y_bottom_left + height)).clamp(0.0, 1.0);
    OcrTextBlock {
        text,
        bounds: OcrNormalizedRect::clamped(x as f32, top_y as f32, width as f32, height as f32),
        confidence: confidence.clamp(0.0, 1.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blk(text: &str, x: f32, y: f32, w: f32, h: f32) -> OcrTextBlock {
        OcrTextBlock {
            text: text.to_owned(),
            bounds: OcrNormalizedRect::clamped(x, y, w, h),
            confidence: 0.99,
        }
    }

    #[test]
    fn cjk_inline_join_omits_spurious_spaces_between_chinese_and_keeps_latin_spaces() {
        assert_eq!(join_inline_fragments("中文", "测试"), "中文测试");
        assert_eq!(join_inline_fragments("Hello", "World"), "Hello World");
        assert_eq!(join_inline_fragments("截图", "OCR"), "截图 OCR");
        assert_eq!(join_inline_fragments("你好，", "世界"), "你好，世界");
        assert_eq!(
            join_inline_fragments("imple-", "mentation"),
            "implementation"
        );
    }

    #[test]
    fn smart_paragraph_merges_wrapped_lines_and_respects_paragraph_breaks_and_lists() {
        let blocks = vec![
            blk(
                "这是一段很长的中文段落被自动换行到了",
                0.05,
                0.10,
                0.88,
                0.06,
            ),
            blk("第二行继续描述具体内容。", 0.05, 0.18, 0.55, 0.06),
            blk("1. 第一条列表项", 0.05, 0.36, 0.40, 0.06),
            blk("2. 第二条列表项", 0.05, 0.44, 0.40, 0.06),
        ];

        let smart = format_ocr_blocks(&blocks, OcrLayoutMode::SmartParagraph);
        assert_eq!(
            smart,
            "这是一段很长的中文段落被自动换行到了第二行继续描述具体内容。\n\n1. 第一条列表项\n2. 第二条列表项"
        );

        let preserved = format_ocr_blocks(&blocks, OcrLayoutMode::PreserveLines);
        assert_eq!(
            preserved,
            "这是一段很长的中文段落被自动换行到了\n第二行继续描述具体内容。\n1. 第一条列表项\n2. 第二条列表项"
        );
    }

    #[test]
    fn multi_column_layout_reads_left_column_before_right_column() {
        let blocks = vec![
            blk("Left 1", 0.05, 0.10, 0.30, 0.06),
            blk("Right 1", 0.60, 0.10, 0.30, 0.06),
            blk("Left 2", 0.05, 0.22, 0.30, 0.06),
            blk("Right 2", 0.60, 0.22, 0.30, 0.06),
        ];
        let out = format_ocr_blocks(&blocks, OcrLayoutMode::PreserveLines);
        assert_eq!(out, "Left 1\nLeft 2\n\nRight 1\nRight 2");
    }

    #[test]
    fn preserve_lines_restores_code_indentation() {
        let blocks = vec![
            blk("fn main() {", 0.05, 0.10, 0.30, 0.06),
            blk("println!(\"hi\");", 0.15, 0.20, 0.40, 0.06),
            blk("}", 0.05, 0.30, 0.04, 0.06),
        ];
        let out = format_ocr_blocks(&blocks, OcrLayoutMode::PreserveLines);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "fn main() {");
        assert!(lines[1].starts_with("  "));
        assert!(lines[1].trim() == "println!(\"hi\");");
        assert_eq!(lines[2], "}");
    }
}
