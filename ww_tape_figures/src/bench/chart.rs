//! Horizontal bar charts of bench numbers: panels over the same rows, each its own scale (a small multiple, never two
//! scales on one axis), side by side in lines one above the other. Panels of one quantity on several machines share a
//! scale ([share]) and a line.
//! A bar carries its value at its end and as a tooltip.

use crate::svg::Svg;

/// One series: its name in the legend and the class its bars take.
pub struct Series {
    pub name: String,
    pub class: &'static str,
}

/// A panel: what its axis measures and each row's value per series (None: no bar), with an optional word after a
/// bar's value (`tags`, by row and series; empty: none). `scale` fixes its axis' range; None: from its own values. A
/// `heading` above the axis names what the panel is of, such as its machine.
pub struct Panel {
    pub heading: Option<String>,
    pub axis: String,
    pub log: bool,
    pub digits: usize,
    pub values: Vec<Vec<Option<f64>>>,
    pub tags: Vec<Vec<Option<String>>>,
    pub scale: Option<(f64, f64)>,
}

/// A chart: its rows, its series, its lines of panels one above the other, each line's panels side by side, and the
/// lines of a note under the legend (where and at what load it ran).
pub struct Chart {
    pub label: String,
    pub rows: Vec<String>,
    pub series: Vec<Series>,
    pub lines: Vec<Vec<Panel>>,
    pub note: Vec<String>,
}

const BAR: f64 = 12.0;
const BAR_GAP: f64 = 2.0;
const ROW_GAP: f64 = 14.0;
const PANEL: f64 = 230.0;
const PANEL_GAP: f64 = 60.0;
const TOP: f64 = 40.0;
/// The room a panel's heading takes above its axis title.
const HEADING: f64 = 18.0;
/// The width of a character of a row label, at the figures' 13 px.
const CHAR: f64 = 6.6;
/// The width of a character of small text.
const SMALL_CHAR: f64 = 6.0;

/// `v` with `digits` decimals, or with 3 significant digits where `digits` would round it to 0.
pub fn fmt(v: f64, digits: usize) -> String {
    let unit = libm::pow(10.0, -(digits as f64));
    if v != 0.0 && v.abs() < unit / 2.0 {
        let d = (2.0 - libm::floor(libm::log10(v.abs()))) as usize;
        format!("{v:.d$}")
    } else {
        format!("{v:.digits$}")
    }
}

/// The range a panel's axis spans: its `scale`, else [span] of its values.
fn range(p: &Panel) -> (f64, f64) {
    p.scale
        .unwrap_or_else(|| span(p.values.iter().flatten().flatten().copied(), p.log))
}

/// Give `panels` one scale: the [span] of all their values.
pub fn share(panels: &mut [Panel]) {
    let log = panels.iter().any(|p| p.log);
    let all: Vec<f64> = panels
        .iter()
        .flat_map(|p| p.values.iter().flatten().flatten().copied())
        .collect();
    let scale = span(all.into_iter(), log);
    for p in panels {
        p.scale = Some(scale);
    }
}

/// The range an axis over `vals` spans: from 0, or from a power of ten below the smallest value on a log axis.
fn span(vals: impl Iterator<Item = f64> + Clone, log: bool) -> (f64, f64) {
    let max = vals.clone().fold(0.0f64, f64::max);
    if log {
        let min = vals.filter(|v| *v > 0.0).fold(f64::MAX, f64::min);
        let lo = libm::pow(10.0, libm::floor(libm::log10(min)));
        let hi = libm::pow(10.0, libm::ceil(libm::log10(max)));
        (lo, hi.max(lo * 10.0))
    } else {
        (0.0, nice(max))
    }
}

/// The smallest of 1, 2 or 5 times a power of ten at or above `v`.
fn nice(v: f64) -> f64 {
    if v <= 0.0 {
        return 1.0;
    }
    let p = libm::pow(10.0, libm::floor(libm::log10(v)));
    [1.0, 2.0, 5.0, 10.0]
        .into_iter()
        .map(|m| m * p)
        .find(|n| *n >= v)
        .unwrap_or(10.0 * p)
}

/// Where value `v` falls on a panel `PANEL` wide over `(lo, hi)`.
fn at(v: f64, (lo, hi): (f64, f64), log: bool) -> f64 {
    let f = if log {
        if v <= lo {
            0.0
        } else {
            libm::log10(v / lo) / libm::log10(hi / lo)
        }
    } else {
        v / hi
    };
    f.clamp(0.0, 1.0) * PANEL
}

/// The ticks of an axis over `(lo, hi)`: each power of ten on a log axis, five steps on a linear one.
fn ticks((lo, hi): (f64, f64), log: bool) -> Vec<f64> {
    if log {
        let mut t = vec![lo];
        while t.last().is_some_and(|x| *x < hi * 0.999) {
            t.push(t.last().map_or(hi, |x| x * 10.0));
        }
        t
    } else {
        (0..=5).map(|i| hi * f64::from(i) / 5.0).collect()
    }
}

fn tick_label(v: f64) -> String {
    if v >= 1.0 || v == 0.0 {
        format!("{v}")
    } else {
        let d = (-libm::floor(libm::log10(v))) as usize;
        format!("{v:.d$}")
    }
}

/// The sizes every line of a chart shares: the top of its plot below its titles, the height of a row and of the plot,
/// and the width of the row labels.
struct Frame {
    top: f64,
    row_height: f64,
    plot_height: f64,
    labels: f64,
}

/// The gap between two lines of panels, below the tick labels of the upper one.
const LINE_GAP: f64 = 30.0;

impl Chart {
    /// The chart as SVG.
    pub fn svg(&self) -> String {
        let top = if self.lines.iter().flatten().any(|p| p.heading.is_some()) {
            TOP + HEADING
        } else {
            TOP
        };
        let n = self.series.len() as f64;
        let row_height = n * BAR + (n - 1.0) * BAR_GAP + ROW_GAP;
        let longest = self
            .rows
            .iter()
            .map(|r| r.chars().count())
            .max()
            .unwrap_or(0);
        let f = Frame {
            top,
            row_height,
            plot_height: row_height * self.rows.len() as f64,
            labels: CHAR * longest as f64 + 14.0,
        };
        let note = self
            .note
            .iter()
            .map(|l| l.chars().count())
            .max()
            .unwrap_or(0);
        let panels = self.lines.iter().map(Vec::len).max().unwrap_or(1) as f64;
        let width = (f.labels + panels * PANEL + (panels - 1.0) * PANEL_GAP + 50.0)
            .max(f.labels + SMALL_CHAR * note as f64 + 10.0);
        let line_height = top + f.plot_height + LINE_GAP;
        let lines = self.lines.len() as f64;
        let height = line_height * lines - LINE_GAP + 66.0 + 18.0 * self.note.len() as f64;
        let mut s = Svg::new(width, height, &self.label);
        for (k, line) in self.lines.iter().enumerate() {
            self.line(&mut s, line, k as f64 * line_height, &f);
        }
        // the legend, below the axes
        let mut x = f.labels;
        let y = line_height * (lines - 1.0) + top + f.plot_height + 36.0;
        for series in &self.series {
            s.rect((x, y - 9.0), (12.0, 10.0), 2.0, series.class);
            s.text(x + 17.0, y, "start", "small", &series.name);
            x += 30.0 + 7.0 * series.name.chars().count() as f64;
        }
        for (i, line) in self.note.iter().enumerate() {
            s.text(
                f.labels,
                y + 22.0 + 18.0 * i as f64,
                "start",
                "small soft",
                line,
            );
        }
        s.finish()
    }

    /// One line of panels side by side, `y0` below the chart's top, with the row labels at its left.
    fn line(&self, s: &mut Svg, panels: &[Panel], y0: f64, f: &Frame) {
        let top = y0 + f.top;
        for (k, p) in panels.iter().enumerate() {
            let x0 = f.labels + k as f64 * (PANEL + PANEL_GAP);
            let r = range(p);
            if let Some(h) = &p.heading {
                s.text(x0, y0 + 16.0, "start", "strong", h);
            }
            s.text(x0, top - 24.0, "start", "strong", &p.axis);
            let base = top + f.plot_height;
            for t in ticks(r, p.log) {
                let x = x0 + at(t, r, p.log);
                s.line((x, top - 6.0), (x, base), "thin");
                s.text(x, base + 14.0, "middle", "small soft", &tick_label(t));
            }
            for (i, vals) in p.values.iter().enumerate() {
                let y_row = top + i as f64 * f.row_height;
                for (j, v) in vals.iter().enumerate() {
                    let (Some(v), Some(series)) = (v, self.series.get(j)) else {
                        continue;
                    };
                    let y = y_row + j as f64 * (BAR + BAR_GAP);
                    let w = at(*v, r, p.log).max(1.0);
                    let label = match p.tags.get(i).and_then(|t| t.get(j)).cloned().flatten() {
                        Some(tag) => format!("{} {tag}", fmt(*v, p.digits)),
                        None => fmt(*v, p.digits),
                    };
                    let row = self.rows.get(i).map_or("", String::as_str);
                    let what = p
                        .heading
                        .as_ref()
                        .map_or_else(String::new, |h| format!("{h}, "));
                    s.rect_titled(
                        (x0, y),
                        (w, BAR),
                        series.class,
                        &format!("{what}{row}, {}: {label}", series.name),
                    );
                    s.text(x0 + w + 4.0, y + BAR - 2.0, "start", "small", &label);
                }
            }
            s.line((x0, top - 6.0), (x0, base), "line");
        }
        for (i, row) in self.rows.iter().enumerate() {
            let y = top + i as f64 * f.row_height + (f.row_height - ROW_GAP) / 2.0 + 4.0;
            s.text(f.labels - 10.0, y, "end", "", row);
        }
    }
}
