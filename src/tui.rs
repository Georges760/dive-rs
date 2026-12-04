use std::cell::Cell as StateCell;
use std::path::PathBuf;

use anyhow::{Context, Result};
use blit::input::{Input, Key};
use blit::{state, Constraints, PhysicalRect, Scope, Sides, Size, Widget};
use blit_tui::cell::{Cell, CellStyle};
use blit_tui::color::Color;
use blit_tui::layout::{Justify, Sizing};
use blit_tui::text::{
    RichText, Span, SpanStyle, Text, TextAttributes, TextOptions, TextOverflow, TextWrap,
};
use blit_tui::widgets::block::{Block, Border, Title, TitlePosition};
use blit_tui::widgets::scroll::{Scroll, ScrollState};
use blit_tui::{interact, TuiContext, Ui};

use crate::flow;
use crate::stats::{stats, Period, Stats};
use crate::types::{DiveLog, DiveMode};
use crate::viewer::{
    alarm_text, computer_numbers, dip_rows, dive_fields, hours, mode_short, nearest_sample, range,
    sample_readout, sample_values, stats_summary, tissue_range, Logbook, Profile,
};

struct App {
    logbook: Logbook,
    scroll: ScrollState,
    show_depth: bool,
    show_temp: bool,
    show_pressure: bool,
    /// The figures of the statistics page, while it is the one shown
    stats: Option<Stats>,
    /// Sample picked on the chart, as (dive index, sample index). Set while
    /// the detail panel borrows the dive, hence the cell.
    cursor: StateCell<Option<(usize, usize)>>,
}

impl App {
    fn new(path: PathBuf, dives: Vec<DiveLog>) -> Self {
        Self {
            logbook: Logbook::new(path, dives),
            scroll: ScrollState::new(),
            show_depth: true,
            show_temp: true,
            show_pressure: true,
            stats: None,
            cursor: StateCell::new(None),
        }
    }

    /// Apply one input event. Returns true when the user asked to quit.
    fn handle_input(&mut self, input: &Input<i32>) -> bool {
        match input {
            // Letters typed in a burst come in one event: each counts
            Input::Text(text) => text
                .chars()
                .any(|letter| self.handle_key(Key::Character(letter))),
            // A letter with ctrl or alt held does nothing
            Input::Key(key) if key.pressed && !matches!(key.key, Key::Character(_)) => {
                self.handle_key(key.key)
            }
            _ => false,
        }
    }

    /// Apply one key, a letter typed or one of the other keys. Returns
    /// true when the user asked to quit.
    fn handle_key(&mut self, key: Key) -> bool {
        // On the statistics page the list is out of sight and of reach
        if self.stats.is_some() {
            match key {
                Key::Character('q') => return true,
                Key::Character('s') => self.stats = None,
                Key::Escape => self.stats = None,
                _ => {}
            }
            return false;
        }

        let logbook = &mut self.logbook;
        let last = logbook.last_row();
        let previous = (logbook.selected, logbook.listed.len());

        match key {
            Key::Character('q') => return true,
            Key::Character('s') => self.stats = Some(stats(&logbook.dives)),
            Key::Character('i') => logbook.toggle_ignored(),
            Key::Character('a') => logbook.toggle_show_ignored(),
            Key::Character('d') => self.show_depth = !self.show_depth,
            Key::Character('t') => self.show_temp = !self.show_temp,
            Key::Character('p') => self.show_pressure = !self.show_pressure,
            Key::Character('j') => logbook.selected = (logbook.selected + 1).min(last),
            Key::Character('k') => logbook.selected = logbook.selected.saturating_sub(1),
            Key::Escape => return true,
            Key::ArrowDown => logbook.selected = (logbook.selected + 1).min(last),
            Key::ArrowUp => logbook.selected = logbook.selected.saturating_sub(1),
            Key::Home => logbook.selected = 0,
            Key::End => logbook.selected = last,
            _ => {}
        }

        if (self.logbook.selected, self.logbook.listed.len()) != previous {
            self.scroll_to_selected();
        }
        false
    }

    /// Keep the selected row inside the list viewport (rows are one cell high).
    fn scroll_to_selected(&mut self) {
        let row = self.logbook.selected as i32;
        let visible = self.scroll.viewport_extent;
        if row < self.scroll.offset {
            self.scroll.scroll_to(row);
        } else if visible > 0 && row + 1 > self.scroll.offset + visible {
            self.scroll.scroll_to(row + 1 - visible);
        }
    }

    fn render(&mut self, mut ui: Ui<'_>) {
        if self.handle_input(ui.input()) {
            ui.context_mut().quit = true;
            return;
        }

        if let Some(stats) = &self.stats {
            render_stats(ui, stats);
            return;
        }

        let mut root = ui.layout(flow::row());
        root.child()
            .item(
                flow::item()
                    .width(Sizing::percent(0.3))
                    .height(Sizing::grow()),
            )
            .build(|ui: Ui<'_>| self.render_dive_list(ui));
        root.child()
            .item(flow::item().grow())
            .build(|ui: Ui<'_>| self.render_detail_panel(ui));
    }

    fn render_dive_list(&mut self, ui: Ui<'_>) {
        let logbook = &mut self.logbook;
        let hint = match (logbook.show_ignored, logbook.ignored()) {
            (true, _) => " i ignore  a hide ignored ".to_string(),
            (false, 0) => " i ignore ".to_string(),
            (false, count) => format!(" i ignore  a show {count} ignored "),
        };

        let mut panel = ui.layout(flow::column()).pad(Sides::all(1));
        panel.insert(
            panel_block(" Dive Log ").title(
                Title::new(&hint)
                    .color(Color::DARK_GRAY)
                    .position(TitlePosition::BottomRight),
            ),
        );

        let selected = logbook.selected;
        let numbers = &logbook.numbers;
        let mut clicked = None;
        Scroll::new(&mut self.scroll)
            .inertia_friction(6.0)
            .begin(panel.child().item(flow::item().grow()))
            .content(|ui| {
                let mut rows = ui.layout(flow::column());
                for (index, &dive_index) in logbook.listed.iter().enumerate() {
                    let dive = &logbook.dives[dive_index];
                    let mut ui = rows
                        .child_in(Scope::ROOT, Name::Dive(dive_index))
                        .item(flow::item().width(Sizing::grow()).height(Sizing::fixed(1)));
                    if ui.interact(interact::press()).clicked {
                        clicked = Some(index);
                    }
                    // An ignored dive is not counted
                    let number = numbers[dive_index].map_or(String::new(), |n| format!("#{n}"));
                    let number = format!(" {number:<4} ");
                    let rest = format!(
                        "{} {:5.1}m {:3}min {}",
                        dive.datetime.format("%Y-%m-%d"),
                        dive.max_depth_m,
                        dive.duration_seconds / 60,
                        mode_short(dive),
                    );
                    if index == selected {
                        ui.insert(Block::new().background(Color::CYAN));
                        ui.insert(
                            Text::new(&format!("{number}{rest}"))
                                .color(Color::BLACK)
                                .attributes(TextAttributes::BOLD),
                        );
                    } else if dive.ignored {
                        ui.insert(Text::new(&format!("{number}{rest}")).color(Color::DARK_GRAY));
                    } else {
                        // The colour of the number alone tells the kind of dive
                        ui.insert(rich(&[
                            (&number, colored(number_color(&dive.dive_mode))),
                            (&rest, SpanStyle::new()),
                        ]));
                    }
                }
            })
            .scrollbar(
                |ui| {
                    // One column wide, beside the rows
                    ui.constrain(Constraints {
                        min: Size::new(1, 0),
                        max: Size::new(1, i32::MAX),
                    });
                },
                |mut ui, active| {
                    let thumb = if active {
                        Color::CYAN
                    } else {
                        Color::DARK_GRAY
                    };
                    ui.insert(Block::new().background(thumb));
                },
            );

        // Under the list, over as many lines as it takes
        if let Some(error) = &logbook.error {
            panel
                .child()
                .item(flow::item().width(Sizing::grow()).height(Sizing::fit()))
                .insert(
                    Text::new(error)
                        .color(Color::RED)
                        .options(TextOptions::new().wrap(TextWrap::Word)),
                );
        }

        if let Some(index) = clicked {
            logbook.selected = index;
        }
    }

    fn render_detail_panel(&self, ui: Ui<'_>) {
        let Some(index) = self.logbook.current() else {
            let mut panel = ui.layout(flow::column()).pad(Sides::all(1));
            panel.insert(panel_block(" Dive Details "));
            panel
                .child()
                .insert(Text::new(" Every dive is ignored: press a to list them"));
            return;
        };
        let dive = &self.logbook.dives[index];

        let mut column = ui.layout(flow::column());
        column
            .child()
            .item(flow::item().width(Sizing::grow()).height(Sizing::fit()))
            .build(|ui: Ui<'_>| render_dive_info(ui, dive, self.logbook.numbers[index]));
        column
            .child()
            .item(flow::item().grow())
            .build(|ui: Ui<'_>| self.render_profile(ui, index, dive));
    }

    /// `index` is that of `dive` among the dives, to tell whose sample is picked.
    fn render_profile(&self, ui: Ui<'_>, index: usize, dive: &DiveLog) {
        if !dive.dips.is_empty() {
            render_dips_table(ui, dive);
            return;
        }

        let mut panel = ui.layout(flow::column()).pad(Sides::all(1));
        panel.insert(
            panel_block(" Depth Profile ").title(
                Title::new(" d depth  t temp  p pressure  s stats  q quit ")
                    .color(Color::DARK_GRAY)
                    .position(TitlePosition::BottomRight),
            ),
        );

        if dive.samples.is_empty() {
            panel.child().insert(Text::new(" No sample data"));
            return;
        }

        let profile = Profile::new(dive);

        // Pressing or dragging on the chart picks the sample under the pointer.
        // Done before the legend row is built so its readout is not a frame late.
        // The area is only known if asked for on every frame
        let chart_id = panel.resolve(Scope::ROOT, Name::Chart);
        let area = panel.node(chart_id).area();
        let pressed = panel.node(chart_id).interact(interact::press()).active;
        let dragged = panel.node(chart_id).interact(interact::drag()).active;
        if pressed || dragged {
            if let (Some(area), Some(pointer)) = (area, panel.mouse_position()) {
                let plot_x = (area.x + LineChart::GUTTER as i32) as f32;
                let plot_width = (area.width - LineChart::GUTTER as i32).max(1) as f32;
                let time_s = ((pointer.x as f32 - plot_x) / plot_width).clamp(0.0, 1.0)
                    * profile.time_bound
                    * 60.0;
                if let Some(sample) = nearest_sample(dive, time_s) {
                    self.cursor.set(Some((index, sample)));
                }
            }
        }
        let picked = match self.cursor.get() {
            Some((dive_index, sample)) if dive_index == index => dive.samples.get(sample),
            _ => None,
        };

        let mut series = Vec::new();
        let mut legend = Vec::new();

        // Temperature and pressure share the depth axis. Drawn first so the
        // depth curve stays on top.
        if let Some(temp) = profile.temp.filter(|_| self.show_temp) {
            legend.push((
                format!(" ━ Temp ({:.0}-{:.0}C)", temp.min, temp.max),
                Color::RED,
            ));
            series.push(Series {
                points: temp.points,
                color: Color::RED,
            });
        }

        // With the second tank of a sidemount pair: their total as "Press",
        // then each tank, "~" when estimated. Backwards here, as the legend
        // reads from the end, the total drawn last to stay on top.
        if self.show_pressure {
            let pair = profile.pressure2.is_some();
            let first = match pair {
                true => ("Press 1", Color::LIGHT_GREEN),
                false => ("Press", Color::GREEN),
            };
            let curves = [
                (profile.pressure2, ("Press 2", Color::LIGHT_YELLOW)),
                (profile.pressure, first),
                (profile.total_pressure, ("Press", Color::GREEN)),
            ];
            for (curve, (name, color)) in curves {
                let Some(curve) = curve else {
                    continue;
                };
                let about = if curve.estimated { "~" } else { "" };
                legend.push((
                    format!(" ━ {name} ({about}{:.0}-{:.0}bar)", curve.max, curve.min),
                    color,
                ));
                series.push(Series {
                    points: curve.points,
                    color,
                });
            }
        }

        if self.show_depth {
            series.push(Series {
                points: profile.depth,
                color: Color::CYAN,
            });
            legend.push((" ━ Depth".to_string(), Color::CYAN));
        }

        let spans: Vec<(&str, SpanStyle)> = legend
            .iter()
            .rev()
            .map(|(label, color)| (label.as_str(), colored(*color)))
            .collect();
        let readout: Vec<(String, Color)> = match picked {
            // Time into the dive, then the time of day
            Some(sample) => sample_values(dive, sample)
                .into_iter()
                .zip([Color::YELLOW, Color::CYAN, Color::GREEN, Color::RED])
                .map(|(text, color)| (format!("{text}  "), color))
                .collect(),
            None => vec![(
                "click the chart to read values  ".to_string(),
                Color::DARK_GRAY,
            )],
        };
        // Two spaces first, to stay clear of the legend
        let readout_spans: Vec<(&str, SpanStyle)> = std::iter::once(("  ", SpanStyle::new()))
            .chain(
                readout
                    .iter()
                    .map(|(text, color)| (text.as_str(), colored(*color))),
            )
            .collect();
        let one_line = TextOptions::new()
            .max_lines(1)
            .overflow(TextOverflow::Ellipsis);

        {
            let mut top = panel
                .child()
                .layout(flow::row().justify(Justify::SpaceBetween));
            // The legend gives way when the two do not fit: the readout is
            // what the click asked for
            top.child()
                .item(flow::item().width(Sizing::grow()).height(Sizing::fixed(1)))
                .insert(rich(&spans).options(one_line));
            top.child().insert(rich(&readout_spans));
        }

        // Two more rows for what the newer logs hold at each sample. Kept
        // even with no sample picked, so that the chart does not move.
        if dive.samples[0].speed_m_min.is_some() {
            let [state, signals, alarms] = picked.map(sample_readout).unwrap_or_default();
            let state = format!(" {state}");
            let mut signals = format!(" {signals}");
            if !alarms.is_empty() && signals.len() > 1 {
                signals.push_str("  ");
            }
            let row = || flow::item().width(Sizing::grow()).height(Sizing::fixed(1));
            panel
                .child()
                .item(row())
                .insert(Text::new(&state).options(one_line));
            panel.child().item(row()).insert(
                rich(&[
                    (&signals, SpanStyle::new()),
                    (&alarms, colored(Color::MAGENTA)),
                ])
                .options(one_line),
            );
        }

        panel
            .child_in(Scope::ROOT, Name::Chart)
            .item(flow::item().grow())
            .insert(LineChart {
                series,
                x_max: profile.time_bound,
                y_max: profile.depth_bound,
                cursor: picked.map(|sample| sample.time_s as f32 / 60.0),
            });
    }
}

pub fn run(input: PathBuf) -> Result<()> {
    let Some(logbook) = Logbook::open(input.clone())? else {
        eprintln!("No dives found in {}", input.display());
        return Ok(());
    };
    let mut app = App::new(logbook.path, logbook.dives);

    // blit owns the terminal: raw mode, alternate screen, keyboard and mouse.
    // It needs the kitty keyboard protocol (kitty, ghostty, ...).
    blit_tui::run(|ui| app.render(ui)).context("Terminal UI failed")?;

    Ok(())
}

/// Colour of the number of a dive in the list: one for the freedive
/// sessions, one for all the other dives.
fn number_color(mode: &DiveMode) -> Color {
    match mode {
        DiveMode::Freedive => Color::CYAN,
        _ => Color::YELLOW,
    }
}

fn panel_block(title: &str) -> Block<'_> {
    Block::new()
        .border(Border::new(Color::Reset))
        .title(Title::new(title))
}

/// The widgets named in the root scope: the chart, whose area and pointer
/// are read before it is built, and the rows of the list, which keep what
/// the mouse does to them when the list changes.
#[derive(Clone, Copy)]
enum Name {
    Chart,
    /// Row of the dive at this index among the dives
    Dive(usize),
}

impl blit::Key for Name {
    fn value(self) -> u64 {
        match self {
            Name::Chart => u64::MAX,
            Name::Dive(index) => index as u64,
        }
    }
}

fn colored(color: Color) -> SpanStyle {
    SpanStyle::new().color(color)
}

/// Text in pieces, each in its own style.
fn rich(pieces: &[(&str, SpanStyle)]) -> Pieces {
    let mut text = String::new();
    let mut spans = Vec::new();
    for &(piece, style) in pieces.iter().filter(|(piece, _)| !piece.is_empty()) {
        let start = text.len();
        text.push_str(piece);
        spans.push(Span::new(start..text.len()).style(style));
    }
    Pieces {
        text,
        spans,
        options: TextOptions::new(),
    }
}

/// [`RichText`] holding its text, to be built from pieces.
struct Pieces {
    text: String,
    spans: Vec<Span>,
    options: TextOptions,
}

impl Pieces {
    fn options(mut self, options: TextOptions) -> Self {
        self.options = options;
        self
    }
}

impl Widget<TuiContext, state::Insert> for Pieces {
    type Response = ();

    fn build(self, mut ui: Ui<'_, state::Insert>) {
        ui.insert(RichText::new(&self.text, &self.spans).options(self.options));
    }
}

/// `number` is that of the dive in the logbook.
fn render_dive_info(ui: Ui<'_>, dive: &DiveLog, number: Option<u32>) {
    let fields = dive_fields(dive).map(|fields| {
        fields
            .into_iter()
            .map(|(label, value)| format!(" {:<11}{value}", format!("{label}:")))
            .collect::<Vec<_>>()
    });

    let mut panel = ui.layout(flow::column()).pad(Sides::all(1));
    panel.insert(panel_block(" Dive Details "));

    // Title line
    let number = match number {
        Some(number) => format!("  Dive #{number}  "),
        None => "  Dive  ".to_string(),
    };
    // The number the dive has on each computer, to find it there
    let on_computers: String = computer_numbers(dive)
        .iter()
        .map(|number| format!("    {number}"))
        .collect();
    let mode = format!("{:?}", dive.dive_mode);
    let count = if dive.dips.is_empty() {
        format!("    ({} samples)", dive.samples.len())
    } else {
        format!("    ({} dips)", dive.dips.len())
    };
    panel.child().insert(rich(&[
        (
            &number,
            colored(Color::CYAN).attributes(TextAttributes::BOLD),
        ),
        (&mode, colored(Color::YELLOW)),
        (&count, SpanStyle::new()),
        (&on_computers, colored(Color::DARK_GRAY)),
        (
            if dive.ignored { "    ignored" } else { "" },
            colored(Color::MAGENTA),
        ),
    ]));

    // Two columns of fields, each taking half of the width
    let fit = || flow::item().width(Sizing::grow()).height(Sizing::fit());
    {
        let mut columns = panel.child().item(fit()).layout(flow::row());
        for lines in &fields {
            let mut column = columns.child().item(fit()).layout(flow::column());
            for line in lines {
                column.child().insert(Text::new(line));
            }
        }
    }

    // The alarms take the full width, and as many lines as they need
    if !dive.alarms.is_empty() {
        let alarms = alarm_text(&dive.alarms);
        let mut row = panel.child().item(fit()).layout(flow::row());
        row.child().insert(Text::new(" Alarms:    "));
        row.child().item(fit()).insert(
            Text::new(&alarms)
                .color(Color::MAGENTA)
                .options(TextOptions::new().wrap(TextWrap::Word)),
        );
    }

    let tissues = [("N2", &dive.tissue_n2_mbar), ("He", &dive.tissue_he_mbar)];
    for (i, (gas, pressures)) in tissues.into_iter().enumerate() {
        if pressures.is_empty() {
            continue;
        }
        panel.child().insert(Text::new(&format!(
            " {:<11}{}  {gas} {} mbar at the start",
            if i == 0 { "Tissues:" } else { "" },
            tissue_bars(pressures),
            tissue_range(pressures),
        )));
    }
}

/// One bar per tissue compartment, from the least to the most loaded.
fn tissue_bars(pressures: &[f64]) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let (min, max) = range(pressures.iter().copied());
    pressures
        .iter()
        .map(|&p| {
            let level = if max > min {
                (p - min) / (max - min)
            } else {
                0.0
            };
            BARS[(level * 7.0).round() as usize]
        })
        .collect()
}

/// Freedive sessions have no depth samples: list the dips instead of a chart.
fn render_dips_table(ui: Ui<'_>, dive: &DiveLog) {
    let mut panel = ui.layout(flow::column()).pad(Sides::all(1));
    panel.insert(panel_block(" Dips "));

    panel.child().insert(
        Text::new("   #   Start   Depth    Time   Surface    Temp")
            .attributes(TextAttributes::BOLD),
    );

    for [number, start, depth, time, surface, temp] in dip_rows(dive) {
        panel.child().insert(Text::new(&format!(
            "  {number:>2}  {start:>6}  {depth:>7}  {time:>5}   {surface:>6}   {temp:>6}"
        )));
    }
}

/// Colours of the countries on the statistics page, the most dived first.
const COUNTRY_COLORS: [Color; 8] = [
    Color::YELLOW,
    Color::CYAN,
    Color::GREEN,
    Color::MAGENTA,
    Color::LIGHT_RED,
    Color::BLUE,
    Color::LIGHT_GREEN,
    Color::LIGHT_BLUE,
];

/// Colour of the dives of a country, by its rank in `Stats::countries`;
/// the dives with no country, under the empty name, are grey.
fn country_color(stats: &Stats, country: usize) -> Color {
    match stats.countries[country].0.as_str() {
        "" => Color::DARK_GRAY,
        _ => COUNTRY_COLORS[country % COUNTRY_COLORS.len()],
    }
}

/// The whole logbook in figures: totals, dives per year and per month of
/// the year with a colour per country, air consumption month after month.
fn render_stats(ui: Ui<'_>, stats: &Stats) {
    let fit = || flow::item().width(Sizing::grow()).height(Sizing::fit());
    let mut page = ui.layout(flow::column());

    // Totals, records and the colours of the countries
    {
        let mut panel = page
            .child()
            .item(fit())
            .layout(flow::column())
            .pad(Sides::all(1));
        panel.insert(
            panel_block(" Statistics ").title(
                Title::new(" s dive log  q quit ")
                    .color(Color::DARK_GRAY)
                    .position(TitlePosition::BottomRight),
            ),
        );

        for line in stats_summary(stats) {
            panel.child().insert(Text::new(&format!(" {line}")));
        }

        let legend: Vec<(String, Color)> = stats
            .countries
            .iter()
            .enumerate()
            .map(|(index, (name, dives))| {
                let name = if name.is_empty() { "no country" } else { name };
                (format!(" ■ {name} {dives} "), country_color(stats, index))
            })
            .collect();
        let spans: Vec<(&str, SpanStyle)> = legend
            .iter()
            .map(|(text, color)| (text.as_str(), colored(*color)))
            .collect();
        panel.child().insert(rich(&spans));
    }

    // A bar cut in stretches, one per country
    let by_country = |period: &Period| -> Vec<(f32, Color)> {
        period
            .by_country
            .iter()
            .enumerate()
            .map(|(country, &dives)| (dives as f32, country_color(stats, country)))
            .collect()
    };
    let chart = |ui: Ui<'_>, title: &str, rows: Vec<BarRow>| {
        let mut panel = ui.layout(flow::column()).pad(Sides::all(1));
        panel.insert(panel_block(title));
        panel.child().item(fit()).insert(BarChart { rows });
    };

    let years = stats
        .years
        .iter()
        .map(|year| BarRow {
            label: year.label.clone(),
            parts: by_country(year),
            text: format!(
                "{} dives  {}  depth avg {:.1} m, max {:.1} m",
                year.dives,
                hours(year.time_s),
                year.avg_depth_m(),
                year.max_depth_m,
            ),
        })
        .collect();
    page.child()
        .item(fit())
        .build(|ui: Ui<'_>| chart(ui, " Per year ", years));

    let mut columns = page.child().item(fit()).layout(flow::row());
    let months = stats
        .months
        .iter()
        .map(|month| BarRow {
            label: month.label.clone(),
            parts: by_country(month),
            text: match month.dives {
                0 => String::new(),
                dives => format!("{dives} dives  {}", hours(month.time_s)),
            },
        })
        .collect();
    columns
        .child()
        .item(fit())
        .build(|ui: Ui<'_>| chart(ui, " Per month of the year ", months));

    // Mean of the dives of each month, a dive counting once whatever its length
    let consumption = stats
        .sac_months
        .iter()
        .map(|month| {
            let sac = month.avg_sac_l_min().unwrap_or(0.0);
            BarRow {
                label: month.label.clone(),
                parts: vec![(sac as f32, Color::GREEN)],
                text: format!("{sac:.1} l/min  {} dives", month.sac_dives),
            }
        })
        .collect();
    columns.child().item(fit()).build(|ui: Ui<'_>| {
        chart(
            ui,
            " Air used per minute at the surface, month by month ",
            consumption,
        )
    });
}

/// One row of a [`BarChart`]: a label, a bar made of coloured stretches
/// laid end to end, and figures after it.
struct BarRow {
    label: String,
    parts: Vec<(f32, Color)>,
    text: String,
}

/// Horizontal bars on one scale, a row each. blit's bar chart stands its
/// bars up, in one colour.
struct BarChart {
    rows: Vec<BarRow>,
}

impl Widget<TuiContext, state::Insert> for BarChart {
    type Response = ();

    fn build(self, mut ui: Ui<'_, state::Insert>) {
        let rows = self.rows.len() as i32;
        ui.measure(move |_, constraints| constraints.constrain(Size::new(0, rows)));
        ui.paint(move |cx, area| self.paint(cx.context_mut(), area));
    }
}

impl BarChart {
    fn paint(&self, context: &mut TuiContext, area: PhysicalRect) {
        let mut cells = context.renderer.cells(area);
        let width = |text: &String| text.chars().count();
        // A blank on each side of the labels
        let labels = self
            .rows
            .iter()
            .map(|row| width(&row.label))
            .max()
            .unwrap_or(0)
            + 2;
        let texts = self
            .rows
            .iter()
            .map(|row| width(&row.text))
            .max()
            .unwrap_or(0)
            + 1;
        // What the labels and the figures leave is for the longest bar
        let room = cells.columns().saturating_sub(labels + texts) as f32;
        let total = |row: &BarRow| row.parts.iter().map(|part| part.0).sum::<f32>();
        let longest = self.rows.iter().map(total).fold(0.0, f32::max);

        for (y, row) in self.rows.iter().enumerate().take(cells.rows()) {
            cells.write(1, y, &row.label, CellStyle::new().foreground(Color::GRAY));

            let (mut end, mut sum) = (0, 0.0);
            for &(value, color) in &row.parts {
                sum += value;
                let reach = if longest > 0.0 {
                    (sum / longest * room).round() as usize
                } else {
                    0
                };
                for x in end..reach {
                    let bar = Cell::new('█').style(CellStyle::new().foreground(color));
                    cells.set_cell(labels + x, y, bar);
                }
                end = end.max(reach);
            }
            // Too little for a cell at this scale, but not nothing
            if end == 0 && sum > 0.0 && room >= 1.0 {
                let color = row
                    .parts
                    .iter()
                    .rev()
                    .find(|part| part.0 > 0.0)
                    .map(|part| part.1);
                let style = CellStyle::new().foreground(color.unwrap_or(Color::Reset));
                cells.set_cell(labels, y, Cell::new('▏').style(style));
                end = 1;
            }
            cells.write(labels + end + 1, y, &row.text, CellStyle::new());
        }
    }
}

/// One curve of a [`LineChart`]: (minutes, metres below the surface).
struct Series {
    points: Vec<(f32, f32)>,
    color: Color,
}

/// Braille line chart with the surface at the top. blit has no line chart.
struct LineChart {
    series: Vec<Series>,
    x_max: f32,
    y_max: f32,
    /// Time of the picked sample (minutes), marked with a vertical line
    cursor: Option<f32>,
}

impl Widget<TuiContext, state::Insert> for LineChart {
    type Response = ();

    fn build(self, mut ui: Ui<'_, state::Insert>) {
        ui.measure(|_, constraints| constraints.constrain(Size::ZERO));
        ui.paint(move |cx, area| self.paint(cx.context_mut(), area));
    }
}

impl LineChart {
    /// Columns kept on the left for the depth labels and the axis.
    const GUTTER: usize = 5;

    fn paint(&self, context: &mut TuiContext, area: PhysicalRect) {
        let mut cells = context.renderer.cells(area);
        if cells.columns() <= Self::GUTTER + 2 || cells.rows() <= 3 {
            return;
        }

        // The last two rows hold the time axis and its labels
        let width = cells.columns() - Self::GUTTER;
        let height = cells.rows() - 2;
        let axis = CellStyle::new().foreground(Color::GRAY);

        for y in 0..height {
            cells.set_cell(Self::GUTTER - 1, y, Cell::new('│').style(axis));
        }
        cells.set_cell(Self::GUTTER - 1, height, Cell::new('└').style(axis));
        for x in 0..width {
            cells.set_cell(Self::GUTTER + x, height, Cell::new('─').style(axis));
        }

        cells.write(0, 0, "  0m", axis);
        cells.write(0, height / 2, &format!("{:>3.0}m", self.y_max / 2.0), axis);
        cells.write(0, height - 1, &format!("{:>3.0}m", self.y_max), axis);

        let middle = format!("{:.0}", self.x_max / 2.0);
        let end = format!("{:.0} min", self.x_max);
        cells.write(Self::GUTTER, height + 1, "0", axis);
        cells.write(
            Self::GUTTER + (width - middle.len()) / 2,
            height + 1,
            &middle,
            axis,
        );
        cells.write(
            Self::GUTTER + width.saturating_sub(end.len()),
            height + 1,
            &end,
            axis,
        );

        // Each cell is a 2x4 grid of braille dots; later series win the color
        let (dots_x, dots_y) = (width * 2, height * 4);
        let mut grid = vec![(0u8, Color::Reset); width * height];
        for series in &self.series {
            let to_dot = |&(x, y): &(f32, f32)| {
                let x = (x / self.x_max).clamp(0.0, 1.0) * (dots_x - 1) as f32;
                let y = (y / self.y_max).clamp(0.0, 1.0) * (dots_y - 1) as f32;
                (x.round() as i32, y.round() as i32)
            };
            let mut plot = |x: i32, y: i32| {
                const DOTS: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
                let (x, y) = (x as usize, y as usize);
                let cell = &mut grid[(y / 4) * width + x / 2];
                cell.0 |= DOTS[y % 4][x % 2];
                cell.1 = series.color;
            };

            let mut dots = series.points.iter().map(to_dot);
            let Some(mut from) = dots.next() else {
                continue;
            };
            plot(from.0, from.1);
            for to in dots {
                // Bresenham between consecutive samples
                let (dx, dy) = ((to.0 - from.0).abs(), -(to.1 - from.1).abs());
                let (sx, sy) = ((to.0 - from.0).signum(), (to.1 - from.1).signum());
                let mut error = dx + dy;
                while from != to {
                    let doubled = 2 * error;
                    if doubled >= dy {
                        error += dy;
                        from.0 += sx;
                    }
                    if doubled <= dx {
                        error += dx;
                        from.1 += sy;
                    }
                    plot(from.0, from.1);
                }
            }
        }

        if let Some(cursor) = self.cursor {
            let dot = (cursor / self.x_max).clamp(0.0, 1.0) * (dots_x - 1) as f32;
            let column = dot.round() as usize / 2;
            let marker = Cell::new('│').style(CellStyle::new().foreground(Color::YELLOW));
            for y in 0..height {
                cells.set_cell(Self::GUTTER + column, y, marker);
            }
        }

        for (index, &(dots, color)) in grid.iter().enumerate() {
            if dots != 0 {
                let braille = char::from_u32(0x2800 + dots as u32).unwrap_or(' ');
                cells.set_cell(
                    Self::GUTTER + index % width,
                    index / width,
                    Cell::new(braille).style(CellStyle::new().foreground(color)),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use blit::input::{KeyInput, Modifiers, MouseButton};
    use blit::{FrameInfo, Point, Tree};
    use blit_tui::{RendererConfig, TuiRenderer};

    use super::*;
    use crate::types::{DiveData, GasMix, GradientFactors, SafetyStop, Sample, Tank, Water};

    /// Render the viewer off-screen and return what the terminal would show.
    fn screen(app: &mut App, columns: u16, rows: u16) -> String {
        render(app, columns, rows).renderer.plain_text()
    }

    /// Render the viewer off-screen.
    fn render(app: &mut App, columns: u16, rows: u16) -> TuiContext {
        render_after(app, columns, rows, &[])
    }

    /// Render the viewer off-screen once it has taken `inputs`, a frame each.
    fn render_after(app: &mut App, columns: u16, rows: u16, inputs: &[Input<i32>]) -> TuiContext {
        let renderer = TuiRenderer::new(RendererConfig::new().columns(columns).rows(rows));
        let mut context = TuiContext::new(renderer);
        let mut tree: Tree<TuiContext> = Tree::default();
        let info = FrameInfo::new(Size::new(columns as i32, rows as i32));
        // Twice first: the list and the chart place themselves from the frame before
        let inputs = [Input::None, Input::None].iter().chain(inputs);
        for (pass, input) in inputs.enumerate() {
            let now = Duration::from_millis(pass as u64 * 10);
            context.store.clear();
            tree.build(&mut context, info, now, input.clone(), |ui: Ui<'_>| {
                app.render(ui)
            });
            tree.layout(&mut context);
        }
        context.renderer.begin_frame();
        tree.paint(
            &mut context,
            |context, area, _| context.renderer.push_clip(area),
            |context| context.renderer.pop_clip(),
        );
        context.renderer.end_frame();
        context
    }

    /// Letters typed, in one event as when they come in a burst.
    fn typed(letters: &str) -> Input<i32> {
        Input::Text(letters.into())
    }

    fn sample(time_s: u32, depth_m: f64) -> Sample {
        Sample {
            time_s,
            depth_m,
            temp_c: Some(25.4),
            ..Default::default()
        }
    }

    /// A dive as an older log holds it: depth, temperature, tank pressure.
    fn plain_dive() -> DiveLog {
        DiveLog {
            sirius_number: Some(44),
            datetime: chrono::NaiveDate::from_ymd_opt(2025, 8, 1)
                .unwrap()
                .and_hms_opt(16, 3, 0)
                .unwrap(),
            duration_seconds: 2990,
            max_depth_m: 31.2,
            gas_mixes: vec![GasMix {
                o2: 21,
                ..Default::default()
            }],
            samples: vec![sample(0, 2.0), sample(5, 25.6), sample(10, 32.9)],
            site: Some("Blue Hole".to_string()),
            ..Default::default()
        }
    }

    /// The same dive with what the Sirius logs besides.
    fn full_dive() -> DiveLog {
        let mut dive = plain_dive();
        dive.end_datetime = Some(dive.datetime + chrono::Duration::minutes(52));
        dive.avg_depth_m = Some(16.2);
        dive.min_temp_c = Some(20.4);
        dive.max_temp_c = Some(26.1);
        dive.water = Some(Water::Salt);
        dive.atmospheric_mbar = Some(1048);
        dive.surface_interval_s = Some(16180);
        dive.cns_start_pct = Some(0.21);
        dive.cns_end_pct = Some(5.65);
        dive.otu_start = Some(0.54);
        dive.otu_end = Some(14.62);
        dive.gradient_factors = vec![
            GradientFactors { low: 85, high: 85 },
            GradientFactors { low: 95, high: 95 },
        ];
        dive.max_ascent_speed_m_min = Some(14.9);
        dive.battery_start_pct = Some(58);
        dive.battery_end_pct = Some(53);
        dive.alarms = vec!["slow_down".to_string(), "tank_lost_link".to_string()];
        dive.tissue_n2_mbar = (0..16).map(|i| 755.0 + 15.0 * i as f64).collect();
        dive.gas_mixes[0].tank = Some(Tank {
            start_bar: 209.1,
            end_bar: 99.0,
            volume_l: Some(12),
            working_bar: Some(200),
            estimated: false,
        });

        let bottom = &mut dive.samples[1];
        bottom.pressure_bar = Some(190.0);
        bottom.ambient_mbar = Some(3629);
        bottom.speed_m_min = Some(-3.2);
        bottom.ndl_min = Some(17);
        bottom.gf_pct = Some(-42.1);
        bottom.surface_gf_pct = Some(23.6);
        bottom.safety_stop = Some(SafetyStop::Due);
        bottom.gas_time_min = Some(28);
        bottom.sac_l_min = Some(18);

        let deco = &mut dive.samples[2];
        deco.speed_m_min = Some(7.3);
        deco.deco_time_min = Some(1);
        deco.deco_stop_m = Some(3);
        deco.gf_pct = Some(-25.9);
        deco.surface_gf_pct = Some(89.8);
        deco.alarms = vec!["slow_down".to_string(), "nodeco_deco".to_string()];

        dive.samples[0].speed_m_min = Some(0.0);
        dive
    }

    /// Row of the screen on which `text` shows.
    fn row_of(screen: &str, text: &str) -> usize {
        let row = screen.lines().position(|line| line.contains(text));
        row.unwrap_or_else(|| panic!("{text:?} is not on the screen:\n{screen}"))
    }

    #[test]
    fn details_show_what_the_computer_logs_about_the_dive() {
        let mut app = App::new(PathBuf::new(), vec![full_dive()]);
        let screen = screen(&mut app, 120, 36);

        for text in [
            "Date:      2025-08-01 16:03 - 16:55",
            "Max depth: 31.2 m (avg 16.2 m)",
            "Surface:   4:29 h since last dive",
            "Water:     salt, 1048 mbar",
            "Battery:   58 -> 53 %",
            "Temp:      20.4 - 26.1 C",
            "Pressure:  209 -> 99 bar",
            "Tank:      12 l, 200 bar",
            "Air:       8.7 l/min at the surface",
            "GF:        85/85",
            "CNS:       0.2 -> 5.7 %",
            "OTU:       0.5 -> 14.6",
            "Ascent:    14.9 m/min max",
            "Alarms:    slow down, tank lost link",
            "Tissues:   ▁▁▂▂▃▃▄▄▅▅▆▆▇▇██  N2 755-980 mbar at the start",
        ] {
            row_of(&screen, text);
        }
    }

    #[test]
    fn an_estimated_tank_says_so() {
        // The second tank of a sidemount pair, without a transmitter
        let mut dive = full_dive();
        let mut second = dive.gas_mixes[0].clone();
        if let Some(tank) = second.tank.as_mut() {
            (tank.end_bar, tank.estimated) = (120.0, true);
        }
        dive.gas_mixes.push(second);
        dive.samples[1].pressure2_bar = Some(205.0);
        dive.samples[2].pressure2_bar = Some(180.0);
        let mut app = App::new(PathBuf::new(), vec![dive]);

        let text = screen(&mut app, 200, 36);
        row_of(&text, "Pressure:  209 -> 99, ~209 -> 120 bar");
        // Their total, then each tank
        row_of(
            &text,
            "━ Press (~395-370bar) ━ Press 1 (190-190bar) ━ Press 2 (~205-180bar)",
        );

        app.cursor.set(Some((0, 1)));
        row_of(
            &screen(&mut app, 120, 36),
            "00:05 (16:03:05)  25.6 m  190 + ~205 = ~395 bar  25.4 C",
        );
    }

    #[test]
    fn readout_shows_what_the_computer_logs_at_the_picked_sample() {
        let mut app = App::new(PathBuf::new(), vec![full_dive()]);

        app.cursor.set(Some((0, 1)));
        let bottom = screen(&mut app, 120, 36);
        let legend = row_of(&bottom, "00:05 (16:03:05)  25.6 m  190 bar  25.4 C");
        assert_eq!(
            row_of(
                &bottom,
                "↓ 3.2 m/min  NDL 17 min  GF -42 %, surface 24 %  3629 mbar"
            ),
            legend + 1
        );
        assert_eq!(
            row_of(&bottom, "gas for 28 min  18 l/min  safety stop due"),
            legend + 2
        );

        app.cursor.set(Some((0, 2)));
        let deco = screen(&mut app, 120, 36);
        row_of(
            &deco,
            "↑ 7.3 m/min  deco 1 min at 3 m  GF -26 %, surface 90 %",
        );
        row_of(&deco, " slow down, nodeco deco");
    }

    #[test]
    fn dive_from_an_older_log_keeps_its_short_panel() {
        let mut app = App::new(PathBuf::new(), vec![plain_dive()]);
        app.cursor.set(Some((0, 1)));
        let screen = screen(&mut app, 120, 36);

        // Title, three rows of fields, borders: the chart panel comes next
        assert_eq!(row_of(&screen, "Site:      Blue Hole"), 5);
        assert_eq!(row_of(&screen, "Depth Profile"), 7);
        // and the chart right under the legend, with no readout rows between
        let legend = row_of(&screen, "00:05 (16:03:05)  25.6 m  - bar  25.4 C");
        assert!(screen.lines().nth(legend + 1).unwrap().contains(" 0m│"));
    }

    /// Three dives numbered 1 to 3, in the order of a file.
    fn three_dives() -> Vec<DiveLog> {
        (1..=3)
            .map(|number| DiveLog {
                sirius_number: Some(number),
                ..plain_dive()
            })
            .collect()
    }

    fn press(x: usize, y: usize) -> Input<i32> {
        Input::MouseDown {
            position: Point::new(x as i32, y as i32),
            button: MouseButton::Primary,
            modifiers: Modifiers::NONE,
        }
    }

    fn release(x: usize, y: usize) -> Input<i32> {
        Input::MouseUp {
            position: Point::new(x as i32, y as i32),
            button: MouseButton::Primary,
            modifiers: Modifiers::NONE,
            leave: false,
        }
    }

    fn move_to(x: usize, y: usize) -> Input<i32> {
        Input::MouseMove {
            position: Point::new(x as i32, y as i32),
            modifiers: Modifiers::NONE,
        }
    }

    fn key(key: Key) -> Input<i32> {
        Input::Key(KeyInput::new(key))
    }

    #[test]
    fn list_follows_the_keys_and_the_mouse() {
        let dives = (1..=40)
            .map(|number| DiveLog {
                sirius_number: Some(number),
                ..plain_dive()
            })
            .collect();
        let mut app = App::new(PathBuf::new(), dives);
        let text = |app: &mut App, inputs: &[Input<i32>]| {
            render_after(app, 120, 20, inputs).renderer.plain_text()
        };

        // The list scrolls to keep the selected dive in sight
        let last = text(&mut app, &[key(Key::End)]);
        row_of(&last, "Dive #1  Air");
        assert!(row_of(&last, " #1 ") < 19 && !last.contains(" #40 "));
        let first = text(&mut app, &[key(Key::Home)]);
        row_of(&first, "Dive #40  Air");
        assert!(!first.contains(" #1 "));

        // A click picks a row
        let row = row_of(&first, " #38 ");
        let clicked = text(&mut app, &[press(4, row), release(4, row)]);
        row_of(&clicked, "Dive #38  Air");
    }

    #[test]
    fn letters_typed_together_each_count() {
        let mut app = App::new(PathBuf::new(), three_dives());
        // Two rows down, then the depth curve hidden
        assert!(!app.handle_input(&typed("jjd")));
        assert_eq!(app.logbook.selected, 2);
        assert!(!app.show_depth);
        // A q among them quits
        assert!(app.handle_input(&typed("kq")));
    }

    #[test]
    fn a_narrow_terminal_squeezes_the_panels() {
        // The details want more than 60 columns: they are cut, and the
        // panels keep their borders
        let text = screen(&mut App::new(PathBuf::new(), vec![full_dive()]), 60, 20);
        for line in text.lines() {
            assert_eq!(line.chars().count(), 60, "{line:?}");
            assert!(
                matches!(line.chars().last(), Some('│' | '┐' | '┘')),
                "{line:?}"
            );
        }
        // Each column of fields gets half of the room
        row_of(&text, "│ Date:      2025-08- Gas:       21% O2  │");
    }

    #[test]
    fn pressing_or_dragging_on_the_chart_picks_a_sample() {
        let mut app = App::new(PathBuf::new(), vec![plain_dive()]);
        let shown = screen(&mut app, 120, 36);
        // The plot starts right of the axis on the line of the surface
        let y = row_of(&shown, " 0m│");
        let line = shown.lines().nth(y).unwrap();
        let x = line[..line.find(" 0m│").unwrap()].chars().count() + 4;
        let text = |app: &mut App, inputs: &[Input<i32>]| {
            render_after(app, 120, 36, inputs).renderer.plain_text()
        };

        row_of(&text(&mut app, &[press(x, y)]), "00:00 (16:03:00)");
        // Dragged to the far end of the time axis: the last sample
        row_of(
            &text(&mut app, &[press(x, y), move_to(116, y), release(116, y)]),
            "00:10 (16:03:10)",
        );
    }

    #[test]
    fn ignored_dives_are_listed_only_on_request_and_not_counted() {
        let mut dives = three_dives();
        dives[1].ignored = true;
        let mut app = App::new(PathBuf::new(), dives);

        // Two dives left, numbered 2 and 1 whatever the Sirius calls them
        let hidden = screen(&mut app, 120, 36);
        assert_eq!(row_of(&hidden, " #2 "), row_of(&hidden, " #1 ") - 1);
        assert!(!hidden.lines().any(|line| line.starts_with("│ #3")));
        row_of(&hidden, "Dive #2  Air    (3 samples)    Sirius #3");
        row_of(&hidden, "i ignore  a show 1 ignored");

        // Listed again, the ignored dive sits between them without a number
        app.handle_input(&typed("a"));
        let all = screen(&mut app, 120, 36);
        assert_eq!(row_of(&all, " #2 "), row_of(&all, " #1 ") - 2);
        row_of(&all, "i ignore  a hide ignored");
        // The selection stayed where it was
        row_of(&all, "Dive #2  Air");

        // The ignored dive says so when it is the one shown
        app.handle_input(&typed("j"));
        row_of(
            &screen(&mut app, 120, 36),
            "Dive  Air    (3 samples)    Sirius #2    ignored",
        );
    }

    #[test]
    fn ignoring_a_dive_writes_it_to_the_file() {
        let path = std::env::temp_dir().join(format!("dive-rs-{}.json", std::process::id()));
        let read = |path: &PathBuf| -> Vec<(u32, bool)> {
            let data: DiveData =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            data.dives
                .iter()
                .map(|dive| (dive.sirius_number.unwrap_or_default(), dive.ignored))
                .collect()
        };
        let mut app = App::new(path.clone(), three_dives());

        // The list starts on the most recent dive: ignore it
        app.handle_input(&typed("i"));
        // The file keeps its order and every dive, the ignored one marked
        assert_eq!(read(&path), [(1, false), (2, false), (3, true)]);
        let text = screen(&mut app, 120, 36);
        assert!(!text.contains("#3 "));
        // and the next dive takes its place
        row_of(&text, "Dive #2");

        // Listed again, the dive can be taken back
        app.handle_input(&typed("a"));
        app.handle_input(&typed("k"));
        app.handle_input(&typed("i"));
        assert_eq!(read(&path), [(1, false), (2, false), (3, false)]);

        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn dive_stays_when_the_file_cannot_be_written() {
        let path = PathBuf::from("/nonexistent/dives.json");
        let mut app = App::new(path, three_dives());

        app.handle_input(&typed("i"));
        assert!(!app.logbook.dives[2].ignored);
        let text = screen(&mut app, 120, 36);
        row_of(&text, "#3 ");
        // The reason shows under the list, on a few lines
        let error = row_of(&text, "Failed to write");
        assert!(error > row_of(&text, "#1 "));
        row_of(&text, "(os error 2)");
    }

    #[test]
    fn list_can_be_left_empty() {
        let mut dives = three_dives();
        dives.truncate(1);
        dives[0].ignored = true;
        let mut app = App::new(PathBuf::new(), dives);

        // Moving about an empty list does nothing
        app.handle_input(&typed("j"));
        app.handle_input(&typed("i"));
        row_of(
            &screen(&mut app, 120, 36),
            "Every dive is ignored: press a to list them",
        );
    }

    #[test]
    fn dive_from_the_logbook_takes_its_place_by_date() {
        let mut dives = three_dives();
        // Imported from the SSI logbook: a day after the others, and first
        // in the file
        dives.insert(
            0,
            DiveLog {
                datetime: plain_dive().datetime + chrono::Duration::days(1),
                duration_seconds: 4020,
                max_depth_m: 36.0,
                site: Some("Ras il-Hobz".to_string()),
                ..Default::default()
            },
        );
        let mut app = App::new(PathBuf::new(), dives);

        let text = screen(&mut app, 120, 36);
        // First of the list and fourth dive of the logbook, as the latest
        let row = row_of(&text, "#4   2025-08-02  36.0m  67min");
        assert_eq!(row + 1, row_of(&text, "#3 "));
        // The Sirius has no number for it
        row_of(&text, "Dive #4  Air    (0 samples)");
        assert!(!text.contains("Sirius #0"));
        row_of(&text, "Site:      Ras il-Hobz");
        row_of(&text, "No sample data");
        assert!(!text.contains("Gas:"));
    }

    #[test]
    fn numbers_on_both_computers_and_the_positions_show() {
        let at = |lat, lon| Some(crate::types::Position { lat, lon });
        let mut dives = three_dives();
        for dive in &mut dives {
            dive.dsx_number = Some(20);
            dive.start_position = at(36.0175, 14.2528);
            dive.end_position = at(36.01837, 14.25271);
        }
        let mut app = App::new(PathBuf::new(), dives.clone());

        let text = screen(&mut app, 120, 36);
        assert!(text.contains("DSX #20"));
        row_of(&text, "GPS start: 36.01750, 14.25280");
        row_of(&text, "GPS end:   36.01837, 14.25271");

        // No fix before going in: the way out only
        for dive in &mut dives {
            dive.start_position = None;
        }
        let text = screen(&mut App::new(PathBuf::new(), dives), 120, 36);
        assert!(!text.contains("GPS start"));
        row_of(&text, "GPS end:   36.01837, 14.25271");
    }

    #[test]
    fn number_in_the_list_has_the_colour_of_the_kind_of_dive() {
        let mut dives = three_dives();
        dives[1].dive_mode = DiveMode::Freedive;
        let mut app = App::new(PathBuf::new(), dives);

        // What goes to the terminal, escape sequences included
        let context = render(&mut app, 140, 36);
        let output = String::from_utf8_lossy(context.renderer.output());

        // Cyan for the freedive session, yellow for a scuba dive, and the
        // default colour back for the rest of the row
        assert!(output.contains("\x1b[36m #1   \x1b[39m2025-08-01  31.2m  49min Free"));
        assert!(output.contains("\x1b[33m #1   \x1b[39m2025-08-01  31.2m  49min OC Air"));
        // The selected row keeps its own colours, number included
        assert!(output.contains("\x1b[0;1;30;46m #2   2025-08-01"));
    }

    #[test]
    fn statistics_page_sums_up_the_logbook() {
        // Three dives in August 2025, two in Malta and one in France, and a
        // fourth in Malta a year later
        let mut dives = three_dives();
        for (dive, country) in dives.iter_mut().zip(["Malte", "Malte", "France"]) {
            dive.country = Some(country.to_string());
        }
        dives.push(DiveLog {
            sirius_number: Some(4),
            datetime: plain_dive().datetime + chrono::Duration::days(365),
            country: Some("Malte".to_string()),
            max_depth_m: 20.0,
            ..plain_dive()
        });
        let mut app = App::new(PathBuf::new(), dives);

        app.handle_input(&typed("s"));
        let text = screen(&mut app, 120, 36);
        row_of(
            &text,
            "4 dives, 0 freedive sessions, 3 h under water, 1 sites, 2 countries",
        );
        row_of(&text, "Deepest 31.2 m (2025-08-01, Blue Hole)");
        row_of(&text, "■ Malte 3  ■ France 1");
        row_of(&text, "3 dives  2 h  depth avg 31.2 m, max 31.2 m");
        row_of(&text, "1 dives  1 h  depth avg 20.0 m, max 20.0 m");
        row_of(&text, "Aug ");

        // One scale for the bars of a panel: 2025 has three times the dives of 2026
        let bar = |label: &str| {
            let row = text.lines().find(|line| line.contains(label)).unwrap();
            row.matches('█').count()
        };
        assert!(bar(" 2026 ") > 10);
        assert!((bar(" 2025 ") as f64 / bar(" 2026 ") as f64 - 3.0).abs() < 0.2);
        // All four dives are in August
        assert!(bar(" Aug ") > 10);
        assert_eq!(bar(" Jul "), 0);

        // The colours of the countries, in the bar of 2025: Malta then France
        let context = render(&mut app, 120, 36);
        let output = String::from_utf8_lossy(context.renderer.output());
        let bar = output.split("2025\x1b[39m ").nth(1).unwrap();
        assert!(bar.starts_with("\x1b[33m█"));
        assert!(bar.find("\x1b[36m█").unwrap() < bar.find("3 dives").unwrap());

        // The same key leads back to the log
        assert!(!app.handle_input(&typed("s")));
        row_of(&screen(&mut app, 120, 36), "Dive Log");
        // and q quits from the statistics too
        app.handle_input(&typed("s"));
        assert!(app.handle_input(&typed("q")));
    }
}
