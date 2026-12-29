//! Spreadsheet Reader plugin: opens CSV and Excel (.xlsx, .xls) files
//! in a native Korupsi panel, showing data as a table with pagination,
//! search, and sheet selection.

use std::path::Path;
use korupsi_plugin_sdk::app::{run_app, App, Ui, Values};
use korupsi_plugin_sdk::view::*;
use serde_json::Value;

/// How many rows to show at once.
const PAGE_SIZE: usize = 100;

#[derive(Default, Clone)]
struct SheetData {
    name: String,
    header: Vec<String>,
    rows: Vec<Vec<String>>,
}

#[derive(Default)]
struct SpreadsheetReader {
    /// Absolute path of the currently open file.
    path: Option<String>,
    /// Display name (just the file name).
    file_name: String,
    /// All sheets found in the workbook.
    sheets: Vec<SheetData>,
    /// Index into `sheets` currently displayed.
    current_sheet: usize,
    /// Free-text filter applied to every visible column.
    search_query: String,
    /// Current page (0-based).
    current_page: usize,
    /// True while loading a file.
    loading: bool,
    /// Non-fatal message shown in a banner.
    info: Option<String>,
    /// Fatal error message (replaces the whole content area).
    error: Option<String>,
}

impl SpreadsheetReader {
    /// The header of the current sheet.
    fn header(&self) -> &[String] {
        self.sheets.get(self.current_sheet).map(|s| s.header.as_slice()).unwrap_or_default()
    }

    /// All rows of the current sheet (unfiltered).
    fn all_rows(&self) -> &[Vec<String>] {
        self.sheets.get(self.current_sheet).map(|s| s.rows.as_slice()).unwrap_or_default()
    }

    /// Indices into `all_rows()` that match the current search query.
    fn filtered_indices(&self) -> Vec<usize> {
        let rows = self.all_rows();
        if self.search_query.is_empty() {
            return (0..rows.len()).collect();
        }
        let q = self.search_query.to_lowercase();
        rows.iter()
            .enumerate()
            .filter(|(_, row)| row.iter().any(|cell| cell.to_lowercase().contains(&q)))
            .map(|(i, _)| i)
            .collect()
    }

    /// Slice of filtered indices for the current page.
    fn page_indices(&self) -> (usize, Vec<usize>) {
        let all = self.filtered_indices();
        let total = all.len();
        let page = self.current_page.clamp(0, total.saturating_sub(1) / PAGE_SIZE);
        let start = page * PAGE_SIZE;
        let end = (start + PAGE_SIZE).min(total);
        (total, all[start..end].to_vec())
    }

    fn total_pages(&self) -> usize {
        let total = self.filtered_indices().len();
        if total == 0 { 1 } else { total.div_ceil(PAGE_SIZE) }
    }

    /// Parse a file at `path` and populate state.
    fn load_file(&mut self, path: &str) {
        self.loading = true;
        self.error = None;
        self.info = None;
        self.search_query.clear();
        self.current_page = 0;

        let path = path.to_string();
        let result = Self::parse_file(&path);

        match result {
            Ok((sheets, file_name)) => {
                self.path = Some(path);
                self.file_name = file_name;
                self.sheets = sheets;
                self.current_sheet = 0;
                self.loading = false;
                if self.all_rows().is_empty() {
                    self.info = Some("The file contains no data rows.".into());
                }
            }
            Err(e) => {
                self.loading = false;
                self.error = Some(e);
                self.path = None;
                self.file_name.clear();
                self.sheets.clear();
            }
        }
    }

    /// Parse a CSV or Excel file, returning sheets and a display name.
    fn parse_file(path: &str) -> Result<(Vec<SheetData>, String), String> {
        let p = Path::new(path);
        let file_name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();

        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        match ext.as_str() {
            "csv" | "tsv" | "txt" => {
                let delimiter = if ext == "tsv" { b'\t' } else { b',' };
                let sheet = Self::parse_csv(path, delimiter, &file_name)?;
                Ok((vec![sheet], file_name))
            }
            "xlsx" | "xls" | "xlsm" | "xlsb" => Self::parse_excel(path, &file_name),
            _ => Err(format!(
                "Unsupported file format: .{ext}\n\nSupported formats:\n  \
                 \u{2022} CSV  (.csv)\n  \
                 \u{2022} TSV  (.tsv)\n  \
                 \u{2022} Excel (.xlsx, .xls, .xlsm, .xlsb)"
            )),
        }
    }

    fn parse_csv(path: &str, delimiter: u8, name: &str) -> Result<SheetData, String> {
        let mut reader = csv::ReaderBuilder::new()
            .delimiter(delimiter)
            .flexible(true)
            .from_path(path)
            .map_err(|e| format!("Failed to open {name}:\n{e}"))?;

        let header: Vec<String> = reader
            .headers()
            .map_err(|e| format!("Failed to read header row:\n{e}"))?
            .iter()
            .map(|h| h.to_string())
            .collect();

        let mut rows = Vec::new();
        for result in reader.records() {
            let record = result.map_err(|e| format!("Error reading row {}:\n{e}", rows.len() + 2))?;
            let row: Vec<String> = record.iter().map(|f| f.to_string()).collect();
            rows.push(row);
        }

        Ok(SheetData { name: name.to_string(), header, rows })
    }

    fn parse_excel(path: &str, file_name: &str) -> Result<(Vec<SheetData>, String), String> {
        use calamine::{open_workbook_auto, Reader, Sheets};
        use std::fs::File;
        use std::io::BufReader;

        let mut workbook: Sheets<BufReader<File>> =
            open_workbook_auto(path).map_err(|e| format!("Failed to open Excel file {file_name}:\n{e}"))?;

        let sheet_names = workbook.sheet_names().to_vec();
        if sheet_names.is_empty() {
            return Err(format!("The Excel file {file_name} has no sheets."));
        }

        let mut sheets = Vec::new();
        for sname in &sheet_names {
            let range = workbook
                .worksheet_range(sname)
                .map_err(|e| format!("Failed to read sheet \"{sname}\":\n{e}"))?;

            let mut iter = range.rows();

            // First row as header.
            let header: Vec<String> = iter
                .next()
                .map(|row| row.iter().map(cell_to_string).collect())
                .unwrap_or_default();

            let rows: Vec<Vec<String>> = iter
                .map(|row| row.iter().map(cell_to_string).collect())
                .collect();

            sheets.push(SheetData {
                name: sname.clone(),
                header,
                rows,
            });
        }

        Ok((sheets, file_name.to_string()))
    }
}

/// Convert a calamine Data cell to a string.
fn cell_to_string(cell: &calamine::Data) -> String {
    use calamine::Data;
    match cell {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        Data::Float(f) => {
            if f.fract() == 0.0 && f.is_finite() {
                format!("{}", *f as i64)
            } else {
                format!("{f}")
            }
        }
        Data::Int(i) => format!("{i}"),
        Data::Bool(b) => format!("{b}"),
        Data::Error(e) => format!("ERR:{e:?}"),
        Data::DateTime(d) => format!("{d}"),
        Data::DateTimeIso(d) => d.clone(),
        Data::DurationIso(d) => d.clone(),
    }
}

impl App for SpreadsheetReader {
    fn view(&self) -> Node {
        // ── Empty state ──────────────────────────────────────────────────
        if self.path.is_none() && !self.loading {
            return vstack([
                spacer(),
                empty_state(
                    "No File Open",
                    "tablecells",
                    "Open a CSV or Excel file to preview its data.",
                ),
                button("Open File\u{2026}", "open_file").prominent().id("open-btn"),
                spacer(),
            ]);
        }

        // ── Loading ──────────────────────────────────────────────────────
        if self.loading {
            return vstack([
                spacer(),
                hstack([progress(None), text(" Loading\u{2026}")]).spacing(8.0).align("center"),
                spacer(),
            ]);
        }

        // ── Error ────────────────────────────────────────────────────────
        if let Some(err) = &self.error {
            return vstack([
                spacer(),
                vstack([
                    image("exclamationmark.triangle").foreground("red"),
                    text(err).font("body").selectable(),
                ])
                .spacing(12.0)
                .align("center"),
                button("Open Another File\u{2026}", "open_file").prominent().id("err-open-btn"),
                spacer(),
            ]);
        }

        // ── Data view ────────────────────────────────────────────────────
        let header = self.header();
        let all_rows = self.all_rows();
        let (_total_matched, page_indices) = self.page_indices();

        // Build rows for the native table.
        let table_rows: Vec<Vec<String>> = page_indices
            .iter()
            .map(|&idx| {
                if idx < all_rows.len() {
                    all_rows[idx].clone()
                } else {
                    vec!["\u{2014}".to_string(); header.len()]
                }
            })
            .collect();

        // Top bar: file name + actions
        let top_bar = hstack([
            image("doc.text").foreground("secondary"),
            text(&self.file_name).font("headline").id("file-name"),
            spacer(),
            button("", "open_file").icon("arrow.up.doc").help("Open another file").borderless(),
            button("", "close_file").icon("xmark.circle").help("Close file").borderless(),
        ])
        .spacing(6.0)
        .padding(8.0);

        // Sheet picker (only for Excel with multiple sheets).
        let sheet_picker = if self.sheets.len() > 1 {
            let current_name = self.sheets.get(self.current_sheet).map(|s| s.name.as_str()).unwrap_or("");
            let mut items: Vec<Node> = self
                .sheets
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    button(&s.name, &format!("sheet:{}", i)).checked(i == self.current_sheet)
                })
                .collect();
            items.insert(0, text("Sheet:").font("caption").foreground("secondary"));
            let sheet_menu = menu(current_name, items).id("sheet-picker");
            hstack([text("Sheet:").font("caption").foreground("secondary"), sheet_menu])
                .spacing(6.0)
                .padding(8.0)
        } else {
            spacer()
        };

        // Search bar
        let search_bar = hstack([
            image("magnifyingglass").foreground("secondary"),
            text_field("search", "Filter rows\u{2026}")
                .on_change("search")
                .id("search-field"),
            if !self.search_query.is_empty() {
                button("", "clear_search").icon("xmark.circle.fill").borderless().help("Clear filter")
            } else {
                spacer()
            },
        ])
        .spacing(6.0)
        .padding(8.0);

        // Pagination
        let total_filtered = self.filtered_indices().len();
        let total_pages = self.total_pages();
        let _current_page_display = self.current_page.min(total_pages.saturating_sub(1)) + 1;

        let pagination = if total_filtered > PAGE_SIZE {
            let showing_from = self.current_page * PAGE_SIZE + 1;
            let showing_to = (showing_from + PAGE_SIZE - 1).min(total_filtered);
            hstack([
                button("", "prev_page")
                    .icon("chevron.left")
                    .borderless()
                    .disabled(self.current_page == 0),
                text(&format!("{showing_from}\u{2013}{showing_to} of {total_filtered}"))
                    .font("caption")
                    .foreground("secondary"),
                button("", "next_page")
                    .icon("chevron.right")
                    .borderless()
                    .disabled(self.current_page + 1 >= total_pages),
            ])
            .spacing(4.0)
            .padding(8.0)
        } else {
            spacer()
        };

        // The native table
        let data_table = if header.is_empty() {
            text("No columns found.").foreground("secondary")
        } else if table_rows.is_empty() {
            if self.search_query.is_empty() {
                empty_state("No Data", "tray", "The file has no data rows.")
            } else {
                empty_state("No Match", "magnifyingglass", &format!("No rows match \"{}\".", self.search_query))
            }
        } else {
            scroll([table(header, &table_rows)])
        };

        // Status bar
        let status = hstack([
            text(&format!("{} rows \u{00d7} {} cols", all_rows.len(), header.len()))
                .font("caption")
                .foreground("secondary"),
            spacer(),
            if total_filtered < all_rows.len() {
                text(&format!("{} filtered", total_filtered)).font("caption").foreground("orange")
            } else {
                spacer()
            },
        ])
        .padding(8.0);

        // Info banner
        let banner = self.info.as_ref().map(|msg| {
            hstack([
                image("info.circle").foreground("accent"),
                text(msg).font("caption").foreground("secondary"),
            ])
            .spacing(6.0)
            .padding(8.0)
        });

        // Assemble
        let mut children: Vec<Node> = Vec::new();
        children.push(top_bar);
        if let Some(b) = banner {
            children.push(b);
        }
        children.push(sheet_picker);
        children.push(search_bar);
        children.push(pagination);
        children.push(data_table);
        children.push(status);

        vstack(children).spacing(0.0)
    }

    fn on_action(&mut self, action: &str, values: &Values, ui: &mut Ui) {
        match action {
            "open_file" => {
                // Use the editor file picker; result arrives in on_editor_reply.
                korupsi_plugin_sdk::editor::request_tagged(
                    "pick",
                    "editor/chooseFiles",
                    serde_json::json!({
                        "prompt": "Select a CSV or Excel file",
                        "multiple": false,
                    }),
                );
            }
            "close_file" => {
                self.path = None;
                self.file_name.clear();
                self.sheets.clear();
                self.current_sheet = 0;
                self.search_query.clear();
                self.current_page = 0;
                self.loading = false;
                self.error = None;
                self.info = None;
            }
            "search" => {
                self.search_query = values
                    .get("search")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                self.current_page = 0;
            }
            "clear_search" => {
                self.search_query.clear();
                ui.set_value("search", "");
                self.current_page = 0;
            }
            "next_page" => {
                let total_pages = self.total_pages();
                if self.current_page + 1 < total_pages {
                    self.current_page += 1;
                }
            }
            "prev_page" => {
                if self.current_page > 0 {
                    self.current_page -= 1;
                }
            }
            other => {
                if let Some(sheet_idx) = other.strip_prefix("sheet:") {
                    if let Ok(idx) = sheet_idx.parse::<usize>() {
                        if idx < self.sheets.len() {
                            self.current_sheet = idx;
                            self.current_page = 0;
                            self.search_query.clear();
                            ui.set_value("search", "");
                        }
                    }
                }
            }
        }
    }

    fn on_editor_event(&mut self, params: &Value, _ui: &mut Ui) {
        if params["type"] == "customFileOpen" {
            if let Some(path) = params["path"].as_str() {
                self.load_file(path);
            }
        }
    }

    fn on_editor_reply(&mut self, tag: &str, reply: korupsi_plugin_sdk::editor::Reply, _ui: &mut Ui) {
        if tag != "pick" {
            return;
        }
        // Handle the file picker result.
        match reply {
            Ok(val) => {
                let paths = val["paths"].as_array().and_then(|a| {
                    a.first().and_then(|v| v.as_str().map(String::from))
                });
                if let Some(path) = paths {
                    self.load_file(&path);
                }
            }
            Err(e) => {
                self.error = Some(format!("File picker failed:\n{e}"));
            }
        }
    }
}

fn main() {
    run_app(SpreadsheetReader::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reader_with_rows(count: usize) -> SpreadsheetReader {
        let rows = (0..count).map(|i| vec![format!("row {i}"), if i % 2 == 0 { "Even".into() } else { "odd".into() }]).collect();
        SpreadsheetReader { sheets: vec![SheetData { name: "s".into(), header: vec!["name".into(), "kind".into()], rows }], ..Default::default() }
    }

    fn csv_file(name: &str, text: &str) -> String {
        let path = std::env::temp_dir().join(format!("korupsi-sheet-{}-{name}", std::process::id()));
        std::fs::write(&path, text).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn search_matches_any_cell_ignoring_case() {
        let mut reader = reader_with_rows(4);
        reader.search_query = "EVEN".into();
        assert_eq!(reader.filtered_indices(), [0, 2]);
    }

    #[test]
    fn a_page_holds_at_most_page_size_rows() {
        let mut reader = reader_with_rows(PAGE_SIZE + 5);
        reader.current_page = 1;
        let (total, rows) = reader.page_indices();
        assert_eq!((total, rows.len(), reader.total_pages()), (PAGE_SIZE + 5, 5, 2));
    }

    #[test]
    fn a_page_past_the_end_shows_the_last_one() {
        let mut reader = reader_with_rows(3);
        reader.current_page = 9;
        assert_eq!(reader.page_indices().1, [0, 1, 2]);
    }

    #[test]
    fn an_empty_sheet_has_one_page() {
        assert_eq!(reader_with_rows(0).total_pages(), 1);
    }

    #[test]
    fn csv_reads_the_header_and_ragged_rows() {
        let path = csv_file("ragged.csv", "a,b\n1,2\n3\n");
        let (sheets, name) = SpreadsheetReader::parse_file(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(sheets[0].header, ["a", "b"]);
        assert_eq!(sheets[0].rows, [vec!["1", "2"], vec!["3"]]);
        assert!(name.ends_with("ragged.csv"));
    }

    #[test]
    fn tsv_splits_on_tabs() {
        let path = csv_file("tabs.tsv", "a\tb\n1\t2\n");
        let (sheets, _) = SpreadsheetReader::parse_file(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(sheets[0].rows, [vec!["1", "2"]]);
    }

    #[test]
    fn an_unknown_extension_is_refused() {
        let error = SpreadsheetReader::parse_file("/tmp/notes.pdf").err().unwrap_or_default();
        assert!(error.starts_with("Unsupported file format: .pdf"), "{error}");
    }

    #[test]
    fn whole_floats_show_without_a_fraction() {
        assert_eq!(cell_to_string(&calamine::Data::Float(3.0)), "3");
        assert_eq!(cell_to_string(&calamine::Data::Float(2.5)), "2.5");
    }
}
