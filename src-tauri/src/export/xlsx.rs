// 极简纯 Rust xlsx 生成器：手写 OOXML + zip::ZipWriter
use crate::types::{ExportBundleFile, XlsxColumn, XlsxSheet};
use chrono::{Local, TimeZone};
use serde_json::Value;
use std::io::{Cursor, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const XML_HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const ROW_HEIGHT: f64 = 22.5;
const ROW_HEIGHT_ATTR: &str = r#" ht="22.5" customHeight="1""#;
const EPOCH_1900_OFFSET: f64 = 25569.0;
const MS_PER_DAY: f64 = 86_400_000.0;

const LINK_STYLE: usize = 2;
const FIRST_FORMAT_STYLE: usize = 3;
const MAX_LINK_LENGTH: usize = 2079;

fn zip_entries(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, String> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(9));
    for (name, content) in entries {
        writer.start_file(*name, options).map_err(|e| e.to_string())?;
        writer.write_all(content).map_err(|e| e.to_string())?;
    }
    let cursor = writer.finish().map_err(|e| e.to_string())?;
    Ok(cursor.into_inner())
}

/// 通用 zip 打包，供「分割导出」把多个文件装进一个压缩包
pub fn build_zip(files: &[ExportBundleFile]) -> Result<Vec<u8>, String> {
    let refs: Vec<(&str, &[u8])> = files
        .iter()
        .map(|f| (f.name.as_str(), f.content.as_bytes()))
        .collect();
    zip_entries(&refs)
}

/// XML 1.0 转义；过滤掉 XML 1.0 非法控制字符
pub fn escape_xml(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        let cp = ch as u32;
        if cp <= 0x08 || cp == 0x0b || cp == 0x0c || (0x0e..=0x1f).contains(&cp) {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// 列序号转字母：0 → A、26 → AA
fn column_letter(index: usize) -> String {
    let mut letters = Vec::new();
    let mut n = index as isize;
    while n >= 0 {
        let rem = (n % 26) as u8;
        letters.push((b'A' + rem) as char);
        n = (n / 26) - 1;
    }
    letters.into_iter().rev().collect()
}

/// 工作表名限制：31 字符以内且不含 : \ / ? * [ ]
fn safe_sheet_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            ':' | '\\' | '/' | '?' | '*' | '[' | ']' => ' ',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim();
    let base = if trimmed.is_empty() {
        "Sheet1"
    } else {
        trimmed
    };
    base.chars().take(31).collect()
}

/// 毫秒时间戳转本地时间的 Excel 1900 序列号
fn excel_serial(ms: f64) -> f64 {
    let offset_ms = Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .map(|dt| dt.offset().local_minus_utc() as f64 * 1000.0)
        .unwrap_or(0.0);
    (ms + offset_ms) / MS_PER_DAY + EPOCH_1900_OFFSET
}

fn number_format_code(column: &XlsxColumn) -> Option<String> {
    let decimals = column.decimals.unwrap_or(2).min(10) as usize;
    let tail = if decimals > 0 {
        format!(".{}", "0".repeat(decimals))
    } else {
        String::new()
    };
    match column.format.as_deref() {
        Some("datetime") => Some("yyyy-mm-dd hh:mm:ss".to_string()),
        Some("percent") => Some(format!("0{tail}%")),
        Some("number") => Some(format!("#,##0{tail}")),
        _ => None,
    }
}

struct StyleTable {
    column_styles: Vec<usize>,
    xml: String,
}

fn build_styles(columns: &[XlsxColumn]) -> StyleTable {
    let mut codes: Vec<String> = Vec::new();
    let mut column_styles = Vec::with_capacity(columns.len());

    for col in columns {
        if col.format.as_deref() == Some("link") {
            column_styles.push(LINK_STYLE);
            continue;
        }
        if let Some(code) = number_format_code(col) {
            let idx = if let Some(pos) = codes.iter().position(|c| c == &code) {
                pos
            } else {
                codes.push(code);
                codes.len() - 1
            };
            column_styles.push(FIRST_FORMAT_STYLE + idx);
        } else {
            column_styles.push(0);
        }
    }

    let num_fmts = if codes.is_empty() {
        String::new()
    } else {
        let items: String = codes
            .iter()
            .enumerate()
            .map(|(i, code)| {
                format!(
                    r#"<numFmt numFmtId="{}" formatCode="{}"/>"#,
                    164 + i,
                    escape_xml(code)
                )
            })
            .collect();
        format!(r#"<numFmts count="{}">{items}</numFmts>"#, codes.len())
    };

    let mut cell_xfs = vec![
        r#"<xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>"#.to_string(),
        r#"<xf numFmtId="0" fontId="1" fillId="2" borderId="0" xfId="0" applyFont="1" applyFill="1" applyAlignment="1"><alignment vertical="center"/></xf>"#.to_string(),
        r#"<xf numFmtId="0" fontId="2" fillId="0" borderId="0" xfId="0" applyFont="1" applyAlignment="1"><alignment wrapText="1" vertical="top"/></xf>"#.to_string(),
    ];
    for i in 0..codes.len() {
        cell_xfs.push(format!(
            r#"<xf numFmtId="{}" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1"/>"#,
            164 + i
        ));
    }

    let xml = format!(
        concat!(
            r#"{head}<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">"#,
            "{num_fmts}",
            r#"<fonts count="3">"#,
            r#"<font><sz val="11"/><color rgb="FF000000"/><name val="Calibri"/><family val="2"/></font>"#,
            r#"<font><b/><sz val="11"/><color rgb="FF000000"/><name val="Calibri"/><family val="2"/></font>"#,
            r#"<font><u/><sz val="11"/><color rgb="FF0563C1"/><name val="Calibri"/><family val="2"/></font>"#,
            r#"</fonts>"#,
            r#"<fills count="3">"#,
            r#"<fill><patternFill patternType="none"/></fill>"#,
            r#"<fill><patternFill patternType="gray125"/></fill>"#,
            r#"<fill><patternFill patternType="solid"><fgColor rgb="FFF0F0F0"/><bgColor indexed="64"/></patternFill></fill>"#,
            r#"</fills>"#,
            r#"<borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>"#,
            r#"<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>"#,
            r#"<cellXfs count="{xf_count}">{xfs}</cellXfs>"#,
            r#"<cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles>"#,
            r#"</styleSheet>"#,
        ),
        head = XML_HEAD,
        num_fmts = num_fmts,
        xf_count = cell_xfs.len(),
        xfs = cell_xfs.join(""),
    );

    StyleTable { column_styles, xml }
}

fn cell_xml(cell_ref: &str, style_index: usize, value: &Value, format: Option<&str>) -> String {
    let style = if style_index > 0 {
        format!(r#" s="{style_index}""#)
    } else {
        String::new()
    };
    match value {
        Value::Null => String::new(),
        Value::Number(num) => {
            let Some(v) = num.as_f64() else {
                return String::new();
            };
            if !v.is_finite() {
                return String::new();
            }
            let numeric = if format == Some("datetime") {
                excel_serial(v)
            } else {
                v
            };
            format!(r#"<c r="{cell_ref}"{style}><v>{numeric}</v></c>"#)
        }
        Value::String(s) => {
            if s.is_empty() {
                return String::new();
            }
            format!(
                r#"<c r="{cell_ref}"{style} t="inlineStr"><is><t xml:space="preserve">{}</t></is></c>"#,
                escape_xml(s)
            )
        }
        Value::Bool(b) => {
            let text = if *b { "true" } else { "false" };
            format!(r#"<c r="{cell_ref}"{style} t="inlineStr"><is><t>{text}</t></is></c>"#)
        }
        other => {
            let text = other.to_string();
            if text.is_empty() {
                String::new()
            } else {
                format!(
                    r#"<c r="{cell_ref}"{style} t="inlineStr"><is><t xml:space="preserve">{}</t></is></c>"#,
                    escape_xml(&text)
                )
            }
        }
    }
}

struct SheetLink {
    cell_ref: String,
    target: String,
    location: Option<String>,
}

fn is_linkable(value: &Value) -> Option<&str> {
    let s = value.as_str()?;
    let lower = s.to_ascii_lowercase();
    if (lower.starts_with("http://") || lower.starts_with("https://")) && s.len() <= MAX_LINK_LENGTH
    {
        Some(s)
    } else {
        None
    }
}

fn collect_links(sheet: &XlsxSheet) -> Vec<SheetLink> {
    let mut links = Vec::new();
    for (col_idx, col) in sheet.columns.iter().enumerate() {
        if col.format.as_deref() != Some("link") {
            continue;
        }
        let letter = column_letter(col_idx);
        for (row_idx, row) in sheet.rows.iter().enumerate() {
            let Some(cell) = row.get(col_idx) else {
                continue;
            };
            let Some(url) = is_linkable(cell) else {
                continue;
            };
            let (target, location) = match url.find('#') {
                Some(pos) => (url[..pos].to_string(), Some(url[pos + 1..].to_string())),
                None => (url.to_string(), None),
            };
            links.push(SheetLink {
                cell_ref: format!("{letter}{}", row_idx + 2),
                target,
                location,
            });
        }
    }
    links
}

fn build_worksheet(sheet: &XlsxSheet, column_styles: &[usize], links: &[SheetLink]) -> String {
    let columns = &sheet.columns;
    let rows = &sheet.rows;
    let letters: Vec<String> = (0..columns.len()).map(column_letter).collect();
    let last_col = letters.last().map(String::as_str).unwrap_or("A");
    let dimension = format!("A1:{last_col}{}", rows.length_plus_one());

    let cols = if columns.iter().any(|c| c.width.is_some()) {
        let items: String = columns
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let w = c.width.unwrap_or(12.0);
                format!(
                    r#"<col min="{}" max="{}" width="{w}" customWidth="1"/>"#,
                    i + 1,
                    i + 1
                )
            })
            .collect();
        format!("<cols>{items}</cols>")
    } else {
        String::new()
    };

    let header_cells: String = columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            cell_xml(
                &format!("{}1", letters[i]),
                1,
                &Value::String(c.title.clone()),
                None,
            )
        })
        .collect();
    let header = format!(r#"<row r="1"{ROW_HEIGHT_ATTR}>{header_cells}</row>"#);

    let body: String = rows
        .iter()
        .enumerate()
        .map(|(row_idx, row)| {
            let r = row_idx + 2;
            let cells: String = columns
                .iter()
                .enumerate()
                .map(|(col_idx, col)| {
                    let val = row.get(col_idx).unwrap_or(&Value::Null);
                    cell_xml(
                        &format!("{}{}", letters[col_idx], r),
                        column_styles[col_idx],
                        val,
                        col.format.as_deref(),
                    )
                })
                .collect();
            format!(r#"<row r="{r}"{ROW_HEIGHT_ATTR}>{cells}</row>"#)
        })
        .collect();

    let auto_filter = if rows.is_empty() {
        String::new()
    } else {
        format!(r#"<autoFilter ref="{dimension}"/>"#)
    };

    let hyperlinks = if links.is_empty() {
        String::new()
    } else {
        let items: String = links
            .iter()
            .enumerate()
            .map(|(i, link)| {
                let loc = link
                    .location
                    .as_deref()
                    .map(|l| format!(r#" location="{}""#, escape_xml(l)))
                    .unwrap_or_default();
                format!(
                    r#"<hyperlink ref="{}" r:id="rId{}"{loc}/>"#,
                    link.cell_ref,
                    i + 1
                )
            })
            .collect();
        format!("<hyperlinks>{items}</hyperlinks>")
    };

    format!(
        concat!(
            r#"{head}<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
            r#"<dimension ref="{dimension}"/>"#,
            r#"<sheetViews><sheetView workbookViewId="0"><pane ySplit="1" topLeftCell="A2" activePane="bottomLeft" state="frozen"/></sheetView></sheetViews>"#,
            r#"<sheetFormatPr defaultRowHeight="{ROW_HEIGHT}" customHeight="1"/>"#,
            "{cols}",
            "<sheetData>{header}{body}</sheetData>",
            "{auto_filter}",
            "{hyperlinks}",
            "</worksheet>",
        ),
        head = XML_HEAD,
        dimension = dimension,
        ROW_HEIGHT = ROW_HEIGHT,
        cols = cols,
        header = header,
        body = body,
        auto_filter = auto_filter,
        hyperlinks = hyperlinks,
    )
}

trait VecLenExt {
    fn length_plus_one(&self) -> usize;
}

impl<T> VecLenExt for Vec<T> {
    fn length_plus_one(&self) -> usize {
        self.len() + 1
    }
}

/// 把一张表渲染成 `.xlsx` 字节内容
pub fn build_xlsx(sheet: &XlsxSheet) -> Result<Vec<u8>, String> {
    let styles = build_styles(&sheet.columns);
    let name = safe_sheet_name(&sheet.name);
    let links = collect_links(sheet);
    let worksheet_xml = build_worksheet(sheet, &styles.column_styles, &links);

    let content_types = format!(
        concat!(
            r#"{head}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
            r#"<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>"#,
            r#"<Default Extension="xml" ContentType="application/xml"/>"#,
            r#"<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>"#,
            r#"<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>"#,
            r#"<Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>"#,
            "</Types>",
        ),
        head = XML_HEAD,
    );

    let root_rels = format!(
        concat!(
            r#"{head}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>"#,
            "</Relationships>",
        ),
        head = XML_HEAD,
    );

    let workbook = format!(
        concat!(
            r#"{head}<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#,
            r#"<sheets><sheet name="{}" sheetId="1" r:id="rId1"/></sheets>"#,
            "</workbook>",
        ),
        escape_xml(&name),
        head = XML_HEAD,
    );

    let workbook_rels = format!(
        concat!(
            r#"{head}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>"#,
            r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>"#,
            "</Relationships>",
        ),
        head = XML_HEAD,
    );

    let sheet_rels_xml = if !links.is_empty() {
        let items: String = links
            .iter()
            .enumerate()
            .map(|(i, link)| {
                format!(
                    r#"<Relationship Id="rId{}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="{}" TargetMode="External"/>"#,
                    i + 1,
                    escape_xml(&link.target)
                )
            })
            .collect();
        Some(format!(
            r#"{XML_HEAD}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{items}</Relationships>"#
        ))
    } else {
        None
    };

    let mut entries: Vec<(&str, &[u8])> = vec![
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", root_rels.as_bytes()),
        ("xl/workbook.xml", workbook.as_bytes()),
        ("xl/_rels/workbook.xml.rels", workbook_rels.as_bytes()),
        ("xl/styles.xml", styles.xml.as_bytes()),
        ("xl/worksheets/sheet1.xml", worksheet_xml.as_bytes()),
    ];
    if let Some(ref rels) = sheet_rels_xml {
        entries.push(("xl/worksheets/_rels/sheet1.xml.rels", rels.as_bytes()));
    }

    zip_entries(&entries)
}
