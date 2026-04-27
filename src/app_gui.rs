use eframe::egui;
use egui_extras::{Column, TableBuilder};
use rfd::FileDialog;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;

use crate::config_manager::ConfigManager;
use crate::file_manager::{FileManager, WavFileData, WaveSampleRate};
use crate::settings::{AppSettings, DEFAULT_VIRTUAL_DEVICE_NAME};
use crate::wav_file_index::WavFileIndex;
use egui_commonmark::{CommonMarkCache, commonmark_str};
use log::{error, info, warn};
use std::sync::{Arc, Mutex};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");

#[derive(PartialEq, Eq, Clone, Copy)]
/// Represents the selected tab in the main window.
enum Tab {
    Files,
    Options,
    Log,
    Help,
}

pub struct AppGUI<'a> {
    // === App data ===
    // Application settings
    settings: Rc<RefCell<AppSettings>>,
    // Manages a collection of WAV files
    file_manager: &'a mut FileManager,
    // Manages writing Pipewire configuration
    config_manager: &'a ConfigManager,
    // Contains data about WAV files
    all_wav_index: WavFileIndex,
    // Cached filtered items (None when dirty)
    filtered_wav_index: Option<WavFileIndex>,
    // Shared log buffer
    log_buffer: Arc<Mutex<Vec<String>>>,

    // === UI state ===
    // Checksum of selected file (None if none selected)
    selected_checksum: Option<u128>,
    // Currently selected sample rate filter
    sample_rate_filter: WaveSampleRate,
    // Checksum of the WAV file set in installed Pipewire config file if any
    // None = no config, Some(0) = config exists but file is damaged, Some(nonzero) = valid checksum
    config_installed: Option<u128>,
    // Search filter text
    search_text: String,
    // Currently selected tab (Files/Options)
    selected_tab: Tab,
    // Directory path displayed in edit field in options tab
    directory_text: String,
    // Virtual device name displayed in edit field in options tab
    device_name_text: String,
    // UI theme preference (local copy for radio buttons)
    theme_preference: eframe::egui::ThemePreference,
    // Row index to scroll to (None if no scroll requested)
    scroll_to_row: Option<usize>,

    // List of physical audio sinks (each a HashMap of properties)
    sinks: Vec<std::collections::HashMap<String, String>>,

    // Cache for rendering markdown help content
    help_cache: CommonMarkCache,

    // === Modal state ===
    modal_open: bool,
    modal_header: String,
    modal_message: String,

    // === Toast state ===
    toast_text: String,
    toast_shown_at: Option<std::time::Instant>,

    // === Audio state (fed by background poll thread) ===
    audio_state: crate::audio_manager::AudioState,
    audio_rx: mpsc::Receiver<crate::audio_manager::AudioState>,
    poll_tx: mpsc::SyncSender<crate::audio_manager::PollCmd>,

    // === Restart tracking ===
    restart_pending: bool,
    restart_started_at: Option<std::time::Instant>,
}

impl<'a> AppGUI<'a> {
    const METADATA_FRAME_HEIGHT: f32 = 120.0;

    pub fn new(
        cc: &eframe::CreationContext<'_>,
        settings: Rc<RefCell<AppSettings>>,
        file_manager: &'a mut FileManager,
        config_manager: &'a ConfigManager,
        log_buffer: Arc<Mutex<Vec<String>>>,
    ) -> Self {
        // Customize egui here with cc.egui_ctx.set_fonts and cc.egui_ctx.set_visuals.

        let config_installed = Self::check_config_exists(config_manager);
        let sample_rate_filter = WaveSampleRate::F48000;

        // Initialize directory_text from settings
        let current_dir = settings.borrow().get_wav_directory();
        let directory_text = current_dir
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();

        // Initialize device_name_text from settings
        let device_name_text = settings.borrow().virtual_device_name.clone();

        // Initialize theme preference from settings and apply it
        let theme_preference = settings.borrow().theme_preference;
        cc.egui_ctx.set_theme(theme_preference);
        Self::apply_modern_style(&cc.egui_ctx);

        // Load physical sinks list
        let sinks = match config_manager.list_audio_devices() {
            Ok(devices) => ConfigManager::filter_audio_sinks(&devices),
            Err(e) => {
                error!("Failed to list audio devices: {}", e);
                Vec::new()
            }
        };

        // Channels: background thread sends AudioState; main thread sends PollCmd
        let (result_tx, audio_rx) = mpsc::sync_channel::<crate::audio_manager::AudioState>(1);
        let (poll_tx, cmd_rx) = mpsc::sync_channel::<crate::audio_manager::PollCmd>(4);
        let egui_ctx = cc.egui_ctx.clone();

        std::thread::spawn(move || {
            use crate::audio_manager as am;
            use mpsc::RecvTimeoutError;
            use std::time::Duration;

            let mut last = am::AudioState::default();
            loop {
                let (virtual_is_default, current_default_sink) = am::read_default_sink();
                let state = am::AudioState {
                    volume: am::read_volume("@DEFAULT_SINK@").unwrap_or(last.volume),
                    is_muted: am::read_mute("@DEFAULT_SINK@").unwrap_or(last.is_muted),
                    virtual_is_default,
                    virtual_is_loaded: am::is_virtual_loaded(),
                    current_default_sink: if virtual_is_default {
                        String::new()
                    } else {
                        current_default_sink
                    },
                };
                last = state.clone();
                if result_tx.send(state).is_err() {
                    break;
                }
                egui_ctx.request_repaint();

                match cmd_rx.recv_timeout(Duration::from_secs(3)) {
                    Ok(am::PollCmd::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                    Ok(am::PollCmd::PollNow) | Err(RecvTimeoutError::Timeout) => {}
                }
            }
        });

        let mut result = Self {
            settings,
            file_manager,
            config_manager,
            all_wav_index: WavFileIndex::new(),
            log_buffer,
            selected_checksum: None,
            sample_rate_filter,
            config_installed,
            search_text: String::new(),
            selected_tab: Tab::Files,
            modal_open: false,
            modal_header: String::new(),
            modal_message: String::new(),
            directory_text,
            device_name_text,
            theme_preference,
            filtered_wav_index: None,
            scroll_to_row: None,
            sinks,
            help_cache: CommonMarkCache::default(),
            toast_text: String::new(),
            toast_shown_at: None,
            audio_state: crate::audio_manager::AudioState::default(),
            audio_rx,
            poll_tx,
            restart_pending: false,
            restart_started_at: None,
        };

        if let Err(e) = result.safe_rescan() {
            error!("Could not rescan wav directory on startup!. Reason: {}", e);
        }
        result
    }

    /// Nick or node.name for a sink map entry.
    fn sink_nick(sink: &std::collections::HashMap<String, String>) -> &str {
        sink.get("node.nick")
            .or_else(|| sink.get("node.name"))
            .map(String::as_str)
            .unwrap_or("Unknown device")
    }

    /// Refresh the physical sinks list and trigger a poll.
    fn refresh_sinks(&mut self) {
        self.sinks = match self.config_manager.list_audio_devices() {
            Ok(devices) => ConfigManager::filter_audio_sinks(&devices),
            Err(e) => {
                error!("Failed to refresh audio devices: {}", e);
                Vec::new()
            }
        };
        let _ = self.poll_tx.try_send(crate::audio_manager::PollCmd::PollNow);
    }

    /// Display text for the unified output dropdown (reflects live system state).
    fn output_display_text(&self) -> String {
        if self.audio_state.virtual_is_default {
            "🎧  Virtual Surround".to_string()
        } else if self.audio_state.current_default_sink.is_empty() {
            "Auto".to_string()
        } else {
            self.sinks
                .iter()
                .find(|s| {
                    s.get("node.name").map(String::as_str)
                        == Some(&self.audio_state.current_default_sink)
                })
                .map(|s| Self::sink_nick(s).to_string())
                .unwrap_or_else(|| self.audio_state.current_default_sink.clone())
        }
    }

    /// Set the system default output sink and update local state optimistically.
    fn set_output(&mut self, sink_name: &str) {
        crate::audio_manager::set_default_sink(sink_name);
        if sink_name == ConfigManager::VIRTUAL_SINK_NAME {
            self.audio_state.virtual_is_default = true;
            self.audio_state.current_default_sink = String::new();
            self.trigger_toast("✓  Switched to Virtual Surround");
        } else {
            self.audio_state.virtual_is_default = false;
            self.audio_state.current_default_sink = sink_name.to_string();
            let label = if sink_name == "@DEFAULT_SINK@" {
                "Auto".to_string()
            } else {
                self.sinks
                    .iter()
                    .find(|s| s.get("node.name").map(String::as_str) == Some(sink_name))
                    .map(|s| Self::sink_nick(s).to_string())
                    .unwrap_or_else(|| sink_name.to_string())
            };
            self.trigger_toast(&format!("↩  Switched to {}", label));
        }
        let _ = self.poll_tx.try_send(crate::audio_manager::PollCmd::PollNow);
    }

    /// Generate display text for the currently selected sink (including Auto).
/// Checks if Pipewire config exists and returns the checksum if found.
    /// Returns None if config doesn't exist or there's an error.
    fn check_config_exists(config_manager: &ConfigManager) -> Option<u128> {
        match config_manager.config_exists() {
            Ok(Some(checksum)) => Some(checksum),
            Ok(None) => None,
            Err(e) => {
                error!("Error checking config: {}", e);
                None
            }
        }
    }

    fn on_write_config_click(&mut self) {
        if let Some(checksum) = self.selected_checksum {
            let selected_wav = match self.find_wav_by_checksum(checksum) {
                Some(wave) => wave,
                None => {
                    error!("Selected file not found");
                    return;
                }
            };
            let absolute_path = selected_wav.path.as_path();
            let display_path = absolute_path.display().to_string();
            match self.config_manager.write_config(absolute_path) {
                Ok(()) => {
                    // Double-check that config was written correctly and extract the checksum from config
                    match self.config_manager.config_exists() {
                        Ok(Some(checksum)) => {
                            info!("Config written using {}", display_path);
                            self.config_installed = Some(checksum);
                            self.trigger_toast("✓  Device created — restart audio to apply");
                        }
                        Ok(None) => {
                            // Config file doesn't exist after writing - something went wrong
                            error!("Config written but not found afterwards");
                            self.config_installed = None;
                        }
                        Err(e) => {
                            // Error reading config after write
                            error!("Config written but error verifying: {}", e);
                            self.config_installed = None;
                        }
                    }
                }
                Err(e) => {
                    error!("Failed to write config: {}", e);
                }
            }
        } else {
            warn!("No file selected");
        }
    }

    fn on_delete_config_click(&mut self) {
        match self.config_manager.delete_config() {
            Ok(()) => {
                info!("Config deleted");
                self.config_installed = None;
                self.trigger_toast("✓  Device removed");
            }
            Err(e) => {
                error!("Failed to delete config: {}", e);
            }
        }
    }

    /// Shows a modal dialog with a header, message body, and a "Continue" button.
    /// The modal will be displayed until the user clicks "Continue" or closes it.
    fn show_modal(&mut self, header: &str, message: &str) {
        self.modal_open = true;
        self.modal_header = header.to_string();
        self.modal_message = message.to_string();
    }

    /// Find wav data by checksum.
    fn find_wav_by_checksum(&self, checksum: u128) -> Option<&WavFileData> {
        self.all_wav_index.get_by_checksum(checksum)
    }

    /// Get HRTF metadata for the currently selected file, if any.
    fn selected_metadata(&self) -> Option<&crate::descriptions::HRTFMetadata> {
        let checksum = self.selected_checksum?;
        let wave = self.find_wav_by_checksum(checksum)?;
        wave.metadata.as_deref()
    }

    /// Truncate a description to approximately three lines.
    fn truncate_description(description: &str) -> String {
        const MAX_LEN: usize = 240;
        if description.len() <= MAX_LEN {
            return description.to_string();
        }
        let truncated = &description[..MAX_LEN - 3];
        format!("{}...", truncated.trim_end())
    }

    /// Auto‑select the file that matches the installed config (if any).
    fn apply_auto_selection(&mut self) {
        let old_checksum = self.selected_checksum;
        match self.config_installed {
            Some(checksum) if checksum != 0 => {
                if self.find_wav_by_checksum(checksum).is_some() {
                    self.selected_checksum = Some(checksum);
                } else {
                    self.selected_checksum = None;
                }
            }
            _ => {
                self.selected_checksum = None;
            }
        }
        // If selection changed (or newly selected) and we have a filtered index,
        // scroll to the selected row if it's present in the filtered list.
        if self.selected_checksum != old_checksum
            && self.selected_checksum.is_some()
            && let Some(filtered) = self.filtered_wav_index.as_ref()
            && let Some(row) = filtered.index_of_checksum(self.selected_checksum.unwrap())
        {
            self.scroll_to_row = Some(row);
        }
    }

    /// Gives access to filtered items index, recreating it if it is None.
    fn get_filtered_wav_files(&mut self) -> &WavFileIndex {
        if self.filtered_wav_index.is_some() {
            return self.filtered_wav_index.as_ref().unwrap();
        }
        let filter_predicate = |wave: &&WavFileData| {
            let sample_rate_ok = match self.sample_rate_filter {
                WaveSampleRate::Unknown => true,
                WaveSampleRate::Damaged => false,
                _ => wave.sample_rate == self.sample_rate_filter,
            };
            let search_ok = if self.search_text.is_empty() {
                true
            } else {
                let search_lower = self.search_text.to_lowercase();
                let path_lower = wave.relative_path.to_string_lossy().to_lowercase();
                path_lower.contains(&search_lower)
            };
            sample_rate_ok && search_ok
        };
        self.filtered_wav_index = Some(self.all_wav_index.filtered_clone(filter_predicate));
        // After recreating the filtered index, scroll to the selected row if present
        if let Some(checksum) = self.selected_checksum
            && let Some(row) = self
                .filtered_wav_index
                .as_ref()
                .unwrap()
                .index_of_checksum(checksum)
        {
            self.scroll_to_row = Some(row);
        }
        self.filtered_wav_index.as_ref().unwrap()
    }

    /// Renders the file table with two columns: "Files" and "Description".
    fn render_file_table(&mut self, ui: &mut egui::Ui) {
        // Wrap the table in its own frame
        let table_frame = egui::Frame::group(ui.style());
        table_frame.show(ui, |ui| {
            // Create a two-column table using rows() for better performance
            let row_height = 20.0;
            let num_rows = self.get_filtered_wav_files().len();
            let available_width = ui.available_width();
            let available_height: f32 = ui.available_height() - Self::METADATA_FRAME_HEIGHT;

            let mut table_builder = TableBuilder::new(ui)
                .column(Column::initial(available_width * 0.6)) // "Files" column - auto width
                .column(Column::remainder().clip(true)) // "Description" column - takes remaining width
                .max_scroll_height(available_height)
                .auto_shrink([false, false]) // Vertical auto_shrink false to always use available height
                .resizable(true)
                .striped(true)
                .sense(egui::Sense::click()) // Make rows clickable
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center)); // Center content vertically

            // Take the scroll request (if any) so we don't scroll again next frame
            let scroll_row = self.scroll_to_row.take();
            // Apply scroll if requested
            if let Some(row) = scroll_row {
                table_builder = table_builder.scroll_to_row(row, None);
            }

            table_builder
                .header(20.0, |mut header| {
                    header.col(|ui| {
                        ui.heading("Files");
                    });
                    header.col(|ui| {
                        ui.heading("Description");
                    });
                })
                .body(|body| {
                    // Table rows are generated here
                    body.rows(row_height, num_rows, |mut row| {
                        let selected_checksum: Option<u128> = self.selected_checksum;
                        let wave: &WavFileData = self
                            .get_filtered_wav_files()
                            .get_by_index(row.index())
                            .expect("Index out of bounds in table.rows()");
                        let rel_path: &PathBuf = &wave.relative_path;
                        let is_selected: bool = selected_checksum == Some(wave.checksum);
                        let mut label_text: String = rel_path.to_string_lossy().to_string();

                        // Get HRTF metadata for this file (cheap lookup)
                        let description_text: String = wave
                            .metadata
                            .as_ref()
                            .map(|rc| {
                                // Take first line of description, fallback to empty string
                                rc.description
                                    .lines()
                                    .next()
                                    .unwrap_or("")
                                    .trim()
                                    .to_string()
                            })
                            .unwrap_or_default();

                        // Set selection state for the row
                        row.set_selected(is_selected);

                        if wave.sample_rate == WaveSampleRate::Damaged {
                            label_text.insert_str(0, "(Damaged)");
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(label_text).color(egui::Color32::GRAY),
                                    )
                                    .truncate(),
                                );
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(description_text)
                                            .color(egui::Color32::GRAY),
                                    )
                                    .truncate(),
                                );
                            });
                        } else {
                            row.col(|ui| {
                                ui.add(egui::Label::new(label_text).truncate().selectable(false));
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(description_text)
                                        .truncate()
                                        .selectable(false),
                                );
                            });
                        }

                        // Handle row click
                        if row.response().clicked() {
                            self.selected_checksum = Some(wave.checksum);
                        }
                    });
                });
        });
    }

    /// Renders the file list table with two columns: "Files" and "Description".
    fn render_file_list_and_metadata(&mut self, ui: &mut egui::Ui) {
        // Onboarding hint when no device is configured yet
        if self.config_installed.is_none() && self.all_wav_index.len() > 0 {
            let accent = Self::accent_color(ui.ctx());
            let hint_bg = egui::Color32::from_rgba_premultiplied(
                accent.r(), accent.g(), accent.b(), 20,
            );
            egui::Frame::new()
                .fill(hint_bg)
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("👉").size(14.0));
                        ui.label(
                            egui::RichText::new(
                                "Select an IR file below, then click  💾 Create device  to set up virtual surround sound.",
                            )
                            .size(13.0),
                        );
                    });
                });
            ui.add_space(6.0);
        }

        // Filter + search toolbar
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Sample rate:").weak().small());
            let old_filter = self.sample_rate_filter;
            ui.radio_value(&mut self.sample_rate_filter, WaveSampleRate::F48000, "48 kHz");
            ui.radio_value(&mut self.sample_rate_filter, WaveSampleRate::F44100, "44.1 kHz");
            ui.radio_value(&mut self.sample_rate_filter, WaveSampleRate::F96000, "96 kHz");
            ui.radio_value(&mut self.sample_rate_filter, WaveSampleRate::Unknown, "All");
            if old_filter != self.sample_rate_filter {
                self.filtered_wav_index = None;
            }

            ui.add_space(8.0);
            let old_search = self.search_text.clone();
            ui.add(
                egui::TextEdit::singleline(&mut self.search_text)
                    .hint_text("🔍 Search…")
                    .desired_width(180.0),
            );
            if !self.search_text.is_empty() && ui.small_button("✕").clicked() {
                self.search_text.clear();
            }
            if old_search != self.search_text {
                self.filtered_wav_index = None;
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let count = self.get_filtered_wav_files().len();
                ui.label(egui::RichText::new(format!("{count} files")).weak().small());
            });
        });
        ui.add_space(4.0);

        let no_directory = self.directory_text.trim().is_empty();
        let no_files = self.all_wav_index.len() == 0;
        let no_results = self.get_filtered_wav_files().len() == 0;

        if no_directory {
            // Empty state: no directory configured
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("No IR files directory set").size(16.0).strong());
                ui.add_space(6.0);
                ui.label(egui::RichText::new("Choose the folder containing your HRTF .wav files.").weak());
                ui.add_space(12.0);
                let accent = Self::accent_color(ui.ctx());
                if ui.add(
                    egui::Button::new(
                        egui::RichText::new("⚙  Open Options").color(egui::Color32::WHITE).strong(),
                    )
                    .fill(accent)
                    .min_size(egui::vec2(150.0, 32.0)),
                ).clicked() {
                    self.selected_tab = Tab::Options;
                }
            });
        } else if no_files {
            // Empty state: directory set but no wav files found
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("No .wav files found").size(16.0).strong());
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(format!("Directory: {}", self.directory_text.trim()))
                        .small()
                        .weak(),
                );
                ui.add_space(4.0);
                ui.label(egui::RichText::new("Check the path or pick a different folder in Options.").weak());
                ui.add_space(12.0);
                if ui.button("↺  Rescan").clicked() {
                    self.on_rescan_click();
                }
            });
        } else if no_results {
            // Empty state: files exist but filter hides them all
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("No files match the current filter").size(15.0).strong());
                ui.add_space(6.0);
                ui.label(egui::RichText::new("Try a different sample rate or clear the search.").weak());
                ui.add_space(12.0);
                if ui.button("Show all").clicked() {
                    self.sample_rate_filter = WaveSampleRate::Unknown;
                    self.search_text.clear();
                    self.filtered_wav_index = None;
                }
            });
        } else {
            self.render_file_table(ui);
            // Metadata card
            egui::Frame::group(ui.style())
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .max_height(Self::METADATA_FRAME_HEIGHT)
                        .auto_shrink(false)
                        .show(ui, |ui| {
                            if let Some(metadata) = self.selected_metadata() {
                                ui.label(egui::RichText::new(&metadata.hrtf).strong().size(14.5));
                                ui.add_space(2.0);
                                ui.label(
                                    egui::RichText::new(Self::truncate_description(&metadata.description))
                                        .small(),
                                );
                                if !metadata.source.is_empty() {
                                    ui.label(
                                        egui::RichText::new(format!("Source: {}", metadata.source))
                                            .small()
                                            .weak(),
                                    );
                                }
                                if !metadata.credits.is_empty() {
                                    ui.label(
                                        egui::RichText::new(format!("By: {}", metadata.credits))
                                            .small()
                                            .weak(),
                                    );
                                }
                            } else {
                                ui.label(egui::RichText::new("Select a file to see details.").weak().small());
                            }
                        });
                });
        }
    }

    /// Renders the options tab content.
    fn render_options(&mut self, ui: &mut egui::Ui) {
        let card_margin = egui::Margin::same(12);

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // IR Directory card
                egui::Frame::group(ui.style())
                    .inner_margin(card_margin)
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new("IR Files Directory").strong().size(15.0));
                        ui.add_space(2.0);
                        ui.label(egui::RichText::new("Directory containing impulse response files.").weak().small());
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.directory_text)
                                    .hint_text("Path to IR files")
                                    .desired_width(f32::INFINITY),
                            );
                            if ui.button("Browse…").clicked() {
                                let mut dialog = FileDialog::new().set_title("Select IR Files Directory");
                                let current_dir = self.directory_text.trim();
                                if !current_dir.is_empty() {
                                    let path = PathBuf::from(current_dir);
                                    if path.exists() && path.is_dir() {
                                        dialog = dialog.set_directory(path);
                                    }
                                }
                                if let Some(selected_folder) = dialog.pick_folder() {
                                    self.directory_text = selected_folder.to_string_lossy().to_string();
                                    self.on_rescan_click();
                                }
                            }
                            let rescan_enabled = !self.directory_text.trim().is_empty();
                            let rescan_button = ui.add_enabled(rescan_enabled, egui::Button::new("Rescan"));
                            if rescan_button.clicked() {
                                self.on_rescan_click();
                            }
                        });
                    });

                ui.add_space(8.0);

                // Virtual Device Name card
                egui::Frame::group(ui.style())
                    .inner_margin(card_margin)
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new("Virtual Device Name").strong().size(15.0));
                        ui.add_space(2.0);
                        ui.label(egui::RichText::new("Name shown in system audio settings.").weak().small());
                        ui.add_space(6.0);
                        let current_device_name = self.settings.borrow().virtual_device_name.clone();
                        ui.label(
                            egui::RichText::new(format!("Current: {current_device_name}"))
                                .small()
                                .weak(),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.device_name_text)
                                    .hint_text("Virtual device name")
                                    .desired_width(f32::INFINITY),
                            );
                            let current_device_name = self.settings.borrow().virtual_device_name.clone();
                            let default_value = DEFAULT_VIRTUAL_DEVICE_NAME;
                            let trimmed_text = self.device_name_text.trim().to_string();
                            let apply_enabled = !trimmed_text.is_empty() && trimmed_text != current_device_name;
                            let apply_button = ui.add_enabled(apply_enabled, egui::Button::new("Apply"));
                            if apply_button.clicked() {
                                self.on_apply_device_name_click(&trimmed_text);
                            }
                            let default_button_enabled =
                                !(trimmed_text == default_value && current_device_name == default_value);
                            let default_button =
                                ui.add_enabled(default_button_enabled, egui::Button::new("Default"));
                            if default_button.clicked() {
                                self.on_default_device_name_click();
                            }
                        });
                    });

                ui.add_space(8.0);

                // Theme card
                egui::Frame::group(ui.style())
                    .inner_margin(card_margin)
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new("UI Theme").strong().size(15.0));
                        ui.add_space(2.0);
                        ui.label(egui::RichText::new("Application color theme.").weak().small());
                        ui.add_space(6.0);
                        let old_preference = self.theme_preference;
                        self.theme_preference.radio_buttons(ui);
                        if self.theme_preference != old_preference {
                            self.settings.borrow_mut().theme_preference = self.theme_preference;
                            self.write_settings();
                            ui.ctx().set_theme(self.theme_preference);
                            Self::apply_modern_style(ui.ctx());
                        }
                    });

                if self.settings.borrow().dev_mode {
                    ui.add_space(8.0);
                    egui::Frame::group(ui.style())
                        .inner_margin(card_margin)
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new("Developer").strong().size(15.0).color(egui::Color32::YELLOW));
                            ui.add_space(6.0);
                            if ui.button("Show modal test message").clicked() {
                                self.show_modal("Test Modal", "This is a test message to demonstrate the modal dialog functionality. Click 'Continue' to close this dialog.");
                            }
                        });
                }
            });
    }

    /// Renders the log tab content.
    fn render_log(&mut self, ui: &mut egui::Ui) {
        // Update cached log text from buffer
        let logs = match self.log_buffer.lock() {
            Ok(guard) => guard.clone(),
            Err(_) => Vec::new(),
        };

        let row_height = ui.text_style_height(&egui::TextStyle::Body);
        let num_rows = logs.len();
        let available_height = ui.available_height();

        TableBuilder::new(ui)
            .column(Column::remainder())
            .max_scroll_height(available_height)
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .striped(true)
            .body(|body| {
                body.rows(row_height, num_rows, |mut row| {
                    let logline = &logs[row.index()];
                    row.col(|ui| {
                        ui.label(logline);
                    });
                });
            });
    }

    /// Renders the help tab content.
    fn render_help(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                // About section
                ui.heading("About");
                ui.label(format!("IrateGoose v2  (v{})", VERSION));
                ui.hyperlink_to("Home page", REPOSITORY);

                ui.separator();

                // Render the help markdown file
                commonmark_str!(ui, &mut self.help_cache, "docs/goose_help.md");
            });
    }

    /// Handles the "Rescan" button click for WAV directory.
    fn on_rescan_click(&mut self) {
        let dir_text = self.directory_text.trim().to_string();
        if dir_text.is_empty() {
            return;
        }

        let path = PathBuf::from(&dir_text);

        // Check if directory exists and is a directory
        if !path.exists() {
            self.show_modal(
                "Directory Not Found",
                "The specified directory does not exist.",
            );
            return;
        }

        if !path.is_dir() {
            self.show_modal("Not a Directory", "The specified path is not a directory.");
            return;
        }

        // Invalidate filtered items cache
        self.filtered_wav_index = None;

        // Perform safe rescan with the new directory (safe_rescan will handle persistence)
        // We need to set the directory in settings, but safe_rescan will temporarily set to None.
        // However, safe_rescan expects wav_directory to already be set.
        self.settings.borrow_mut().set_wav_directory(Some(path));

        match self.safe_rescan() {
            Ok(_) => {
                info!(
                    "Scanned IR directory: {} ({} files found)",
                    dir_text,
                    self.all_wav_index.len()
                );
            }
            Err(e) => {
                self.show_modal(
                    "Rescan Error",
                    &format!("Failed to rescan directory: {}", e),
                );
            }
        }
    }

    /// Performs a safe rescan. The purpose is to make sure that if
    /// application crashes during rescan, then the faulty directory
    /// is not saved into settings and will not be scanned on restart.
    fn safe_rescan(&mut self) -> anyhow::Result<()> {
        // Clean filtered_items, just to be sure
        self.filtered_wav_index = None;
        // If get_wav_directory is None, skip scanning
        let original_path = self.settings.borrow().get_wav_directory();
        if original_path.is_none() {
            self.all_wav_index.clear();
            return Ok(());
        }

        // If settings.active_wav_directory is used, simply scan
        if !self.settings.borrow().is_wav_directory_set() {
            self.all_wav_index = self.file_manager.rescan_configured_directory()?;
        } else {
            // Temporarily set wav_directory to None and persist
            self.settings.borrow_mut().set_wav_directory(None);
            self.write_settings();

            // Restore original path in memory (but not persisted yet)
            self.settings.borrow_mut().set_wav_directory(original_path);

            // Perform the actual scan
            self.all_wav_index = self.file_manager.rescan_configured_directory()?;

            // Persist the directory after successful scan
            self.write_settings();
        }

        // Update UI state
        // Keep selected_checksum, but verify it still exists after rescan
        if let Some(checksum) = self.selected_checksum
            && self.find_wav_by_checksum(checksum).is_none()
        {
            self.selected_checksum = None;
        }
        // Auto‑select the file that matches the installed config (if any)
        self.apply_auto_selection();
        Ok(())
    }

    /// Handles the "Apply" button click for virtual device name.
    fn on_apply_device_name_click(&mut self, trimmed_text: &str) {
        debug_assert!(!trimmed_text.is_empty());

        // Update settings
        {
            let mut settings = self.settings.borrow_mut();
            settings.virtual_device_name = trimmed_text.to_string();
        }

        // Save settings
        self.write_settings();

        // Show success message
        info!("Device name updated to '{}'", trimmed_text);
    }

    /// Handles the "Default" button click for virtual device name.
    fn on_default_device_name_click(&mut self) {
        // Set text to default
        self.device_name_text = DEFAULT_VIRTUAL_DEVICE_NAME.to_string();
        self.on_apply_device_name_click(DEFAULT_VIRTUAL_DEVICE_NAME);
    }

    /// Write current settings to disk.
    fn write_settings(&mut self) {
        let save_result = self.settings.borrow().save();
        if let Err(e) = save_result {
            self.show_modal("Settings Error", &format!("Failed to save settings: {}", e));
        }
    }

    fn trigger_toast(&mut self, text: &str) {
        self.toast_text = text.to_string();
        self.toast_shown_at = Some(std::time::Instant::now());
    }

    fn restart_audio(&mut self, ctx: &egui::Context) {
        match std::process::Command::new("systemctl")
            .args(["--user", "restart", "wireplumber", "pipewire", "pipewire-pulse"])
            .spawn()
        {
            Ok(_) => {
                info!("Audio services restarting…");
                self.trigger_toast("↺  Restarting audio services…");
                self.restart_pending = true;
                self.restart_started_at = Some(std::time::Instant::now());
                let _ = self.poll_tx.try_send(crate::audio_manager::PollCmd::PollNow);
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
            }
            Err(e) => {
                error!("Failed to restart audio: {}", e);
            }
        }
    }

    fn accent_color(ctx: &egui::Context) -> egui::Color32 {
        if ctx.theme() == egui::Theme::Dark {
            egui::Color32::from_rgb(115, 162, 240)
        } else {
            egui::Color32::from_rgb(55, 120, 230)
        }
    }

    fn apply_modern_style(ctx: &egui::Context) {
        use egui::{FontFamily, FontId, TextStyle};

        let mut style = (*ctx.style()).clone();
        style.spacing.item_spacing = egui::vec2(8.0, 5.0);
        style.spacing.button_padding = egui::vec2(10.0, 6.0);
        style.spacing.window_margin = egui::Margin::same(14);
        style.text_styles = [
            (TextStyle::Small, FontId::new(11.5, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(13.5, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(13.5, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
            (TextStyle::Heading, FontId::new(17.0, FontFamily::Proportional)),
        ]
        .into();
        ctx.set_style(style);

        let mut visuals = ctx.style().visuals.clone();
        let cr = egui::CornerRadius::same(7);
        visuals.window_corner_radius = egui::CornerRadius::same(12);
        visuals.widgets.noninteractive.corner_radius = cr;
        visuals.widgets.inactive.corner_radius = cr;
        visuals.widgets.hovered.corner_radius = cr;
        visuals.widgets.active.corner_radius = cr;
        visuals.widgets.open.corner_radius = cr;

        let accent = Self::accent_color(ctx);
        visuals.selection.bg_fill = egui::Color32::from_rgba_premultiplied(
            accent.r(), accent.g(), accent.b(), 55,
        );
        visuals.hyperlink_color = accent;

        if ctx.theme() == egui::Theme::Dark {
            visuals.panel_fill = egui::Color32::from_rgb(18, 18, 28);
            visuals.window_fill = egui::Color32::from_rgb(26, 26, 40);
            visuals.faint_bg_color = egui::Color32::from_rgb(28, 28, 44);
            visuals.extreme_bg_color = egui::Color32::from_rgb(12, 12, 20);
            visuals.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(38, 38, 58);
            visuals.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(48, 48, 72);
            visuals.widgets.noninteractive.bg_stroke =
                egui::Stroke::new(1.0, egui::Color32::from_rgb(52, 52, 78));
        }

        ctx.set_visuals(visuals);
    }
}

impl<'a> eframe::App for AppGUI<'a> {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Drain background audio state (non-blocking)
        while let Ok(state) = self.audio_rx.try_recv() {
            self.audio_state = state;
        }

        // Track Pipewire restart — poll until virtual device appears or timeout
        if self.restart_pending {
            let elapsed = self.restart_started_at.unwrap().elapsed();
            if self.audio_state.virtual_is_loaded {
                self.restart_pending = false;
                self.trigger_toast("✓  Audio services restarted");
            } else if elapsed > std::time::Duration::from_secs(15) {
                self.restart_pending = false;
                self.trigger_toast("⚠  Device not loaded after restart — check logs");
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
            }
        }

        egui::TopBottomPanel::bottom("status_panel")
            .frame(
                egui::Frame::side_top_panel(&ctx.style())
                    .inner_margin(egui::Margin::symmetric(12, 4)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if self.settings.borrow().dev_mode {
                        ui.label(
                            egui::RichText::new("DEV")
                                .color(egui::Color32::YELLOW)
                                .strong()
                                .small(),
                        );
                        ui.separator();
                    }
                    let last_log = self
                        .log_buffer
                        .lock()
                        .ok()
                        .and_then(|guard| guard.last().cloned())
                        .unwrap_or_default();
                    ui.label(egui::RichText::new(last_log).small());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(format!("v{VERSION}"))
                                .small()
                                .weak(),
                        );
                    });
                });
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.style()).inner_margin(egui::Margin::same(12)))
            .show(ctx, |ui| {
            let is_file_selected = self.selected_checksum.is_some();
            let accent = Self::accent_color(ctx);
            let virtual_loaded = self.audio_state.virtual_is_loaded;
            let is_virtual = self.audio_state.virtual_is_default;
            let active_fill = egui::Color32::from_rgb(34, 160, 90);
            let amber = egui::Color32::from_rgb(220, 155, 35);

            // === Header ===
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("IrateGoosev2").strong().size(15.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(egui::Button::new("❓").frame(false).min_size(egui::vec2(24.0, 24.0)))
                        .on_hover_text("Help").clicked() { self.selected_tab = Tab::Help; }
                    if ui.add(egui::Button::new("⚙").frame(false).min_size(egui::vec2(24.0, 24.0)))
                        .on_hover_text("Settings").clicked() { self.selected_tab = Tab::Options; }
                });
            });

            ui.separator();
            ui.add_space(8.0);

            // Aligned two-row output grid
            // combo_w accounts for: label col (~100px), refresh button (~28px), grid gaps (~16px)
            let combo_w = (ui.available_width() - 144.0).max(60.0);

            let selected_text = self.output_display_text();
            let current_default = self.audio_state.current_default_sink.clone();
            let current_vs_device = self.settings.borrow().output_device.clone();
            let vs_output_text = match &current_vs_device {
                None => "Auto".to_string(),
                Some(node_name) => self
                    .sinks
                    .iter()
                    .find(|s| s.get("node.name").map(|n| n == node_name).unwrap_or(false))
                    .map(|s| Self::sink_nick(s).to_string())
                    .unwrap_or_else(|| node_name.clone()),
            };
            let mut new_output: Option<String> = None;
            let mut new_vs_output: Option<Option<String>> = None;

            egui::Grid::new("output_grid")
                .num_columns(3)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    // Row 1: System output
                    ui.label(egui::RichText::new("System output").weak().size(11.5));
                    egui::ComboBox::from_id_salt("unified_output")
                        .selected_text(&selected_text)
                        .width(combo_w)
                        .show_ui(ui, |ui| {
                            if virtual_loaded {
                                if ui.add(egui::Button::selectable(is_virtual, "🎧  Virtual Surround")).clicked() {
                                    new_output = Some(ConfigManager::VIRTUAL_SINK_NAME.to_string());
                                }
                            } else {
                                ui.add_enabled(false, egui::Button::selectable(false, "🎧  Virtual Surround"))
                                    .on_hover_text("No virtual device — create one in Files tab first.");
                            }
                            ui.separator();
                            let is_auto = !is_virtual && current_default.is_empty();
                            if ui.add(egui::Button::selectable(is_auto, "Auto")).clicked() {
                                new_output = Some("@DEFAULT_SINK@".to_string());
                            }
                            for sink in &self.sinks {
                                if let Some(node_name) = sink.get("node.name") {
                                    let nick = Self::sink_nick(sink);
                                    let sel = !is_virtual && &current_default == node_name;
                                    if ui.add(egui::Button::selectable(sel, nick)).clicked() {
                                        new_output = Some(node_name.clone());
                                    }
                                }
                            }
                        });
                    if ui.small_button("⟳").on_hover_text("Refresh device list").clicked() {
                        self.refresh_sinks();
                    }
                    ui.end_row();

                    // Row 2: Virtual sink output
                    ui.label(egui::RichText::new("Via sink").weak().size(11.5));
                    egui::ComboBox::from_id_salt("vs_sink_output")
                        .selected_text(&vs_output_text)
                        .width(combo_w)
                        .show_ui(ui, |ui| {
                            if ui
                                .add(egui::Button::selectable(current_vs_device.is_none(), "Auto"))
                                .on_hover_text("Let PipeWire route automatically")
                                .clicked()
                            {
                                new_vs_output = Some(None);
                            }
                            for sink in &self.sinks {
                                if let Some(node_name) = sink.get("node.name") {
                                    let nick = Self::sink_nick(sink);
                                    let sel = current_vs_device.as_deref() == Some(node_name.as_str());
                                    if ui.add(egui::Button::selectable(sel, nick)).clicked() {
                                        new_vs_output = Some(Some(node_name.clone()));
                                    }
                                }
                            }
                        });
                    ui.end_row();
                });

            if let Some(name) = new_output { self.set_output(&name); }
            if let Some(device) = new_vs_output {
                self.settings.borrow_mut().output_device = device;
                self.write_settings();
                self.trigger_toast("Output device saved — recreate virtual device to apply");
            }

            // Status line
            ui.add_space(4.0);
            let (status_color, status_text) = if is_virtual && virtual_loaded {
                (active_fill, "● Virtual Surround active".to_string())
            } else if is_virtual && !virtual_loaded {
                (amber, "⚠  Virtual device not running".to_string())
            } else if current_default.is_empty() {
                (ui.visuals().weak_text_color(), "○  Auto".to_string())
            } else {
                (ui.visuals().weak_text_color(), format!("○  {}", &current_default))
            };
            ui.label(egui::RichText::new(&status_text).small().color(status_color));

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(6.0);

            // === Volume — mute icon + label + slider + % in one row ===
            ui.horizontal(|ui| {
                let muted = self.audio_state.is_muted;
                if ui
                    .add(egui::Button::new(if muted { "🔇" } else { "🔊" }).frame(false))
                    .on_hover_text(if muted { "Unmute" } else { "Mute" })
                    .clicked()
                {
                    self.audio_state.is_muted = !muted;
                    crate::audio_manager::apply_mute("@DEFAULT_SINK@", !muted);
                    let _ = self.poll_tx.try_send(crate::audio_manager::PollCmd::PollNow);
                }
                ui.label(egui::RichText::new("Volume").size(11.5).weak());
                ui.add_space(2.0);

                let mut vol = self.audio_state.volume;
                let pct_label = format!("{:.0}%", vol * 100.0);
                let slider_w = (ui.available_width() - 36.0).max(40.0);
                let vol_resp = ui.add_sized(
                    [slider_w, ui.spacing().interact_size.y],
                    egui::Slider::new(&mut vol, 0.0..=1.5)
                        .show_value(false)
                        .trailing_fill(true),
                );

                // Snap marker at 100%
                let tick_x = vol_resp.rect.left() + vol_resp.rect.width() * (1.0 / 1.5);
                ui.painter().line_segment(
                    [
                        egui::pos2(tick_x, vol_resp.rect.top()),
                        egui::pos2(tick_x, vol_resp.rect.bottom()),
                    ],
                    egui::Stroke::new(1.5, egui::Color32::from_rgba_premultiplied(160, 160, 160, 140)),
                );

                let vol_color = if vol > 1.0 { amber } else { ui.visuals().text_color() };
                ui.label(
                    egui::RichText::new(pct_label)
                        .small()
                        .monospace()
                        .color(vol_color),
                );

                if vol_resp.changed() {
                    if (vol - 1.0).abs() < 0.015 {
                        vol = 1.0;
                    }
                    self.audio_state.volume = vol;
                    crate::audio_manager::apply_volume("@DEFAULT_SINK@", vol);
                }
            });

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(4.0);

            // === Device status + contextual actions ===
            ui.horizontal(|ui| {
                let (dot_color, status_label) = match self.config_installed {
                    None => (egui::Color32::from_gray(110), "No device configured".to_string()),
                    Some(0) => (egui::Color32::from_rgb(220, 80, 50), "IR file is damaged".to_string()),
                    Some(checksum) => {
                        if let Some(wave) = self.find_wav_by_checksum(checksum) {
                            if virtual_loaded {
                                (egui::Color32::from_rgb(70, 195, 110), format!("Active: {}", wave.relative_path.display()))
                            } else {
                                (amber, "Config ready — restart to activate".to_string())
                            }
                        } else {
                            (amber, "File not in directory".to_string())
                        }
                    }
                };
                ui.label(egui::RichText::new("●").color(dot_color).size(10.0));
                ui.label(egui::RichText::new(&status_label).small().weak());

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    match self.config_installed {
                        None => {
                            let (fill, tc) = if is_file_selected {
                                (accent, egui::Color32::WHITE)
                            } else {
                                (ui.visuals().widgets.inactive.bg_fill, ui.visuals().weak_text_color())
                            };
                            let btn = ui.add_enabled(
                                is_file_selected,
                                egui::Button::new(egui::RichText::new("💾  Create device").color(tc).strong())
                                    .fill(fill)
                                    .min_size(egui::vec2(140.0, 26.0)),
                            );
                            if btn.clicked() { self.on_write_config_click(); }
                            if !is_file_selected && btn.hovered() {
                                btn.on_hover_text("Select an IR file from the Files tab first.");
                            }
                        }
                        Some(_) => {
                            let restart_btn = ui.add(
                                egui::Button::new("↺  Restart").min_size(egui::vec2(85.0, 26.0)),
                            );
                            if restart_btn.clicked() { self.restart_audio(ctx); }
                            restart_btn.on_hover_text("Restart Pipewire (wireplumber + pipewire + pipewire-pulse)");

                            ui.add_space(2.0);

                            if ui.add(egui::Button::new("✕").min_size(egui::vec2(28.0, 26.0)))
                                .on_hover_text("Remove virtual device")
                                .clicked()
                            {
                                self.on_delete_config_click();
                            }

                            ui.add_space(2.0);

                            let (fill, tc) = if is_file_selected {
                                (accent, egui::Color32::WHITE)
                            } else {
                                (ui.visuals().widgets.inactive.bg_fill, ui.visuals().weak_text_color())
                            };
                            let upd = ui.add_enabled(
                                is_file_selected,
                                egui::Button::new(egui::RichText::new("💾  Update").color(tc).strong())
                                    .fill(fill)
                                    .min_size(egui::vec2(85.0, 26.0)),
                            );
                            if upd.clicked() { self.on_write_config_click(); }
                            if !is_file_selected && upd.hovered() {
                                upd.on_hover_text("Select a different IR file first.");
                            }
                        }
                    }
                });
            });

            ui.add_space(4.0);

            // === Tab bar: Files | Settings | Log ===
            let accent = Self::accent_color(ctx);
            ui.horizontal(|ui| {
                ui.set_height(28.0);
                for (tab, label) in [
                    (Tab::Files, "♪  Files"),
                    (Tab::Options, "⚙  Settings"),
                    (Tab::Log, "🖹  Log"),
                ] {
                    let selected = self.selected_tab == tab;
                    let text_color = if selected { accent } else { ui.visuals().text_color() };
                    let resp = ui.add(
                        egui::Button::new(egui::RichText::new(label).size(13.0).color(text_color))
                            .frame(false)
                            .min_size(egui::vec2(75.0, 28.0)),
                    );
                    if selected {
                        let r = resp.rect;
                        ui.painter().rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(r.min.x + 4.0, r.max.y - 3.0),
                                egui::pos2(r.max.x - 4.0, r.max.y),
                            ),
                            egui::CornerRadius::same(2),
                            accent,
                        );
                    }
                    if resp.clicked() { self.selected_tab = tab; }
                }
            });
            ui.separator();

            // Tab content
            match self.selected_tab {
                Tab::Files => self.render_file_list_and_metadata(ui),
                Tab::Options => self.render_options(ui),
                Tab::Log => self.render_log(ui),
                Tab::Help => self.render_help(ui),
            }

            // Render modal if open
            // Toast overlay
            const TOAST_SECS: f32 = 3.5;
            if let Some(shown_at) = self.toast_shown_at {
                let elapsed = shown_at.elapsed().as_secs_f32();
                if elapsed < TOAST_SECS {
                    let alpha = if elapsed > TOAST_SECS - 0.6 {
                        ((TOAST_SECS - elapsed) / 0.6 * 255.0) as u8
                    } else {
                        255
                    };
                    egui::Area::new(egui::Id::new("toast"))
                        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -24.0))
                        .order(egui::Order::Foreground)
                        .show(ctx, |ui| {
                            let bg = if ctx.theme() == egui::Theme::Dark {
                                egui::Color32::from_rgba_premultiplied(40, 44, 60, alpha)
                            } else {
                                egui::Color32::from_rgba_premultiplied(50, 50, 60, alpha)
                            };
                            let text_color =
                                egui::Color32::from_rgba_premultiplied(220, 220, 220, alpha);
                            egui::Frame::new()
                                .fill(bg)
                                .corner_radius(egui::CornerRadius::same(8))
                                .inner_margin(egui::Margin::symmetric(16, 8))
                                .show(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new(&self.toast_text)
                                            .color(text_color)
                                            .size(13.5),
                                    );
                                });
                        });
                    ctx.request_repaint();
                } else {
                    self.toast_shown_at = None;
                }
            }

            if self.modal_open {
                let modal = egui::Modal::new(egui::Id::new("message_modal")).show(ctx, |ui| {
                    ui.set_width(300.0);

                    // Header
                    ui.heading(&self.modal_header);

                    // Message body
                    ui.label(&self.modal_message);

                    ui.separator();

                    // Continue button
                    if ui.button("Continue").clicked() {
                        ui.close();
                    }
                });

                if modal.should_close() {
                    self.modal_open = false;
                }
            }
        });
    }
}
