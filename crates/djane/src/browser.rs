//! The lower half of the window: the library with its search field in the
//! middle, and one playlist per deck on either side.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use djane_analysis::key::Key as MusicalKey;
use djane_engine::DeckId;
use djane_library::meta::file_stem;
use djane_library::playlist::{self, EntryInfo, Playlist};
use djane_library::scan::{Index, ScanProgress, scan};
use djane_library::search::normalize;
use djane_library::settings::{Paths, Settings};
use djane_library::{Arrangement, Group, Library, Order, Query, TrackMeta};
use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{
    self, Align, Align2, Color32, Key, KeyboardShortcut, Layout, Modifiers, Pos2, Rect, RichText,
    Sense, Stroke, TextStyle, pos2, vec2,
};

use crate::app::clock;
use crate::dialogs::Asked;

const ROW_HEIGHT: f32 = 22.0;
/// How far a track's name stands in from the left under its heading:
/// where the heading's name begins.
const TRACK_INDENT: f32 = 20.0;
/// How far an album's heading, and the tracks under it, stand in from the
/// left under the artist's.
const PART_INDENT: f32 = 16.0;
/// The strip of marks beside the library list: how wide it is at least,
/// which is what a letter takes.
const MARK_STRIP_WIDTH: f32 = 14.0;
/// The room a mark of the strip needs to be read. Where the list is too
/// low for all of them, only every second or third is written.
const MARK_HEIGHT: f32 = 12.0;
/// How far apart the marks stand at most, where there are few of them.
const MARK_STEP: f32 = 20.0;
/// The background of an album's heading under its artist's: between the
/// panel and the artist's heading.
const PART: Color32 = Color32::from_rgb(29, 32, 39);
/// The background of a heading in the library: a shade lighter
/// than the panel, so that the headings show as bands down the list.
const HEADING: Color32 = Color32::from_rgb(34, 38, 47);
/// Colour of a tempo or key that goes with the deck that is playing.
const FITS: Color32 = Color32::from_rgb(110, 210, 130);
/// How often the playlists' files are checked for still being there.
const MISSING_CHECK_EVERY: Duration = Duration::from_secs(2);

/// Something the browser asks the rest of the app to do.
pub enum Request {
    /// Put a track on a deck. `entry` is its place in that deck's own
    /// playlist, if it comes from there: it becomes the playlist's current
    /// entry if the deck takes the track.
    Load { deck: DeckId, path: PathBuf, entry: Option<usize> },
    /// Put the next entry of a deck's playlist on the deck.
    LoadNext(DeckId),
    /// Open a file dialog; its answer comes back through
    /// [`Browser::answer`].
    Ask(Asked),
    /// Preview a track on the headphones; asking again for the track that is
    /// already playing stops it.
    Audition(PathBuf),
    StopAudition,
    SeekAudition(f64),
    /// Measure tempo and key of every track in the library.
    AnalyseAll,
}

/// The tempo and key of the deck that is playing, as they sound now: what
/// other tracks are compared with.
#[derive(Clone, Copy, Debug)]
pub struct Reference {
    pub bpm: f64,
    pub key: Option<MusicalKey>,
    /// How far a track may be sped up or slowed down to meet the tempo, in
    /// percent.
    pub range_percent: f64,
}

impl Reference {
    /// Whether a track at `bpm` can be brought to this tempo within the
    /// pitch range, as it is or at half or double time.
    pub fn tempo_fits(&self, bpm: f64) -> bool {
        if bpm <= 0.0 || self.bpm <= 0.0 {
            return false;
        }
        let range = self.range_percent / 100.0;
        [0.5, 1.0, 2.0].iter().any(|multiple| (self.bpm / (bpm * multiple) - 1.0).abs() <= range)
    }

    /// Whether a track in the key with this Camelot code mixes well with
    /// what is playing: the same key, its relative major or minor, or one
    /// step either way on the wheel.
    pub fn key_fits(&self, camelot: &str) -> bool {
        match (self.key, MusicalKey::from_camelot(camelot)) {
            (Some(playing), Some(key)) => playing.is_compatible_with(&key),
            _ => false,
        }
    }

    /// Whether a track goes with what is playing, for the list that keeps
    /// only such tracks: its tempo can be met, and its key mixes. A track
    /// whose tempo is not known does not, nor one whose key is not known,
    /// unless the key of what is playing is not known either.
    pub fn goes_with(&self, bpm: Option<f64>, camelot: Option<&str>) -> bool {
        bpm.is_some_and(|bpm| self.tempo_fits(bpm))
            && (self.key.is_none() || camelot.is_some_and(|code| self.key_fits(code)))
    }

    /// The reference as far as it decides what goes with it: the tempo to
    /// a twentieth of a beat per minute, so that a list need not be worked
    /// out again for every breath of the pitch fader.
    fn told_apart_by(&self) -> (i64, Option<MusicalKey>, i64) {
        ((self.bpm * 20.0).round() as i64, self.key, (self.range_percent * 100.0).round() as i64)
    }
}

/// What is being dragged with the mouse.
#[derive(Clone, Debug)]
pub enum DragItem {
    /// A track from the library.
    Track(PathBuf),
    /// An entry of a playlist; `list` is the deck's index.
    Entry { list: usize, index: usize },
}

/// The track being previewed, for the strip above the search results.
pub struct AuditionView<'a> {
    pub path: &'a Path,
    pub name: &'a str,
    pub duration_s: f64,
    pub position_s: f64,
}

/// What is known about a track's tempo and key, for the playlist rows.
pub enum TrackFacts {
    Unknown,
    /// Analysis is waiting or running.
    Analysing,
    Known { bpm: Option<f64>, key: Option<String> },
}

/// What the browser needs to know from the rest of the app each frame.
pub struct View<'a> {
    pub audition: Option<AuditionView<'a>>,
    /// A track that is being decoded for previewing.
    pub audition_loading: Option<&'a Path>,
    /// Whether the output device has outputs 3/4 for the headphones.
    pub cue_available: bool,
    /// Whether each deck is playing: a playing deck takes no track.
    pub deck_playing: [bool; 2],
    pub deck_colours: [Color32; 2],
    /// Looks up a track's tempo and key.
    pub facts: &'a dyn Fn(&Path) -> TrackFacts,
    /// What is playing, if anything, for marking tracks that go with it.
    pub reference: Option<Reference>,
}

pub struct PlaylistUi {
    pub deck: DeckId,
    pub list: Playlist,
    /// Load the next entry when the deck's track has played to its end.
    pub auto_load: bool,
    file: PathBuf,
    error: Option<String>,
    /// The playlist's file is there but could not be read: it is set
    /// aside before anything is written in its place.
    unreadable: bool,
    /// The list as it was before it was last cleared, replaced, sorted or
    /// had an entry removed.
    undo: Option<Playlist>,
}

struct ScanJob {
    root: PathBuf,
    progress: Arc<ScanProgress>,
    result: Receiver<ScanOutcome>,
}

/// What a scan hands back: the library, made ready on the scan's own
/// thread, or why the music folder could not be read.
struct ScanOutcome {
    library: Result<Library, String>,
    /// Why the index of what was found could not be kept, if it could not.
    index_error: Option<String>,
}

/// One line of the library list.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Row {
    /// A heading (an artist, an album, a month: what the list is sorted
    /// by): which of the groups.
    Heading(usize),
    /// An album's heading under its artist's: which of the groups, and
    /// which of its parts.
    Part(usize, usize),
    /// A track under its heading: its place in the library.
    Track(usize),
    /// The only track a search found for its heading: heading and track
    /// in one line, so that a search that finds one track each of many
    /// artists does not take two rows for each.
    Only(usize),
}

/// A heading that folds: an artist's (or a month's, a tempo's: what the
/// list is sorted by), or an album's under its artist's.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fold {
    Group(usize),
    Part(usize, usize),
}

pub struct Browser {
    paths: Paths,
    settings: Settings,
    /// A music folder given for this run, used instead of the one in the
    /// settings and never written to them.
    folder_for_this_run: Option<PathBuf>,
    /// A problem with settings or the library to show to the user.
    notice: Option<String>,
    /// The settings file is there but could not be understood: it is set
    /// aside before the settings are written in its place.
    settings_unreadable: bool,
    library: Library,
    scan: Option<ScanJob>,
    query: String,
    /// Indices into the library matching `query`.
    results: Vec<usize>,
    /// What the list is sorted by, and so what its headings are.
    order: Order,
    /// The results taken apart under their headings.
    groups: Vec<Group>,
    /// The lines of the list: the headings, and under each its tracks,
    /// unless they are folded away.
    rows: Vec<Row>,
    /// Per group, the row of its heading.
    group_rows: Vec<usize>,
    /// The marks of the strip beside the list (letters, years, tempos),
    /// and per mark the row of the first heading filed under it.
    marks: Vec<String>,
    mark_rows: Vec<Option<usize>>,
    /// Only the headings are listed, not their tracks: how the list
    /// starts, so that there is as little of it to scroll through as can
    /// be. In a folded list one heading is open at a time.
    folded: bool,
    /// Headings (their [`Group::key`], and that of albums under them) that
    /// are the other way round: what is opened in a folded list (an artist
    /// and one album of his), or what is folded away in an open one.
    turned: HashSet<String>,
    /// Keep only the tracks that go with the deck that is playing.
    fits: bool,
    /// What is playing, as of this frame.
    playing: Option<Reference>,
    /// What the results were narrowed down to going with, if they were
    /// (see [`Reference::told_apart_by`]).
    fits_by: Option<(i64, Option<MusicalKey>, i64)>,
    /// The library has most of the window's width, and the playlists are
    /// one above the other beside it.
    wide: bool,
    /// Whether `results` needs working out again: the library, the query,
    /// or what is known about the tracks has changed.
    results_stale: bool,
    /// Put the cursor into the search field, at the end, in the next frame.
    focus_search: bool,
    /// Set when the library has been replaced, until the app has taken note.
    library_changed: bool,
    /// Which of `rows` the keyboard is on.
    selected: usize,
    scroll_to_selected: bool,
    /// Bring this row to the top of the list in the next frame.
    scroll_to_row: Option<usize>,
    /// The first row in view and how many rows fit, as of the last frame.
    top_row: usize,
    rows_in_view: usize,
    pub playlists: [PlaylistUi; 2],
    /// Playlist entries whose file is not there (a drive not plugged in, a
    /// file moved away), as of the last check.
    missing: HashSet<PathBuf>,
    missing_checked: Option<Instant>,
}

/// A change to a playlist, collected while its rows are drawn and applied
/// afterwards.
enum Edit {
    Remove(usize),
    Drop { item: DragItem, before: usize },
}

impl Browser {
    /// `music_folder` overrides the folder from the settings for this run.
    pub fn new(paths: Paths, music_folder: Option<PathBuf>, ctx: &egui::Context) -> Browser {
        let mut notice = None;
        let mut settings_unreadable = false;
        let settings = match Settings::load_with_problems(&paths.settings_file()) {
            Ok((settings, problems)) => {
                if !problems.is_empty() {
                    notice = Some(format!(
                        "settings.toml: not understood, the usual value is used: {}",
                        problems.join("; ")
                    ));
                }
                settings.within_limits()
            }
            Err(e) => {
                notice = Some(format!("{e:#}; the usual settings are used"));
                settings_unreadable = true;
                Settings::default()
            }
        };

        let playlists = DeckId::ALL.map(|deck| {
            let file = paths.playlist(deck.letter());
            let (entries, error) = match playlist::read(&file) {
                Ok(entries) => (entries, None),
                Err(_) if !file.exists() => (Vec::new(), None),
                Err(e) => (Vec::new(), Some(format!("{e:#}"))),
            };
            let unreadable = error.is_some();
            let list = Playlist::from_entries(entries);
            PlaylistUi { deck, list, auto_load: false, file, error, unreadable, undo: None }
        });

        let (order, wide) = (settings.library_order, settings.library_wide);
        let mut browser = Browser {
            paths,
            settings,
            folder_for_this_run: music_folder,
            notice,
            settings_unreadable,
            library: Library::default(),
            scan: None,
            query: String::new(),
            results: Vec::new(),
            order,
            groups: Vec::new(),
            rows: Vec::new(),
            group_rows: Vec::new(),
            marks: Vec::new(),
            mark_rows: Vec::new(),
            folded: true,
            turned: HashSet::new(),
            fits: false,
            playing: None,
            fits_by: None,
            wide,
            results_stale: true,
            focus_search: false,
            library_changed: false,
            selected: 0,
            scroll_to_selected: false,
            scroll_to_row: None,
            top_row: 0,
            rows_in_view: 0,
            playlists,
            missing: HashSet::new(),
            missing_checked: None,
        };

        // Show what the last run found straight away, then look again.
        if let Some(root) = browser.music_folder() {
            let index = Index::load(&browser.paths.library_index());
            if index.root == root {
                browser.set_library(Library::new(root.clone(), index.tracks));
            }
            browser.start_scan(root, ctx);
        }
        browser
    }

    fn set_library(&mut self, library: Library) {
        self.library = library;
        self.library_changed = true;
        self.results_stale = true;
    }

    /// Whether the library has been replaced since this was last asked.
    pub fn take_library_changed(&mut self) -> bool {
        std::mem::take(&mut self.library_changed)
    }

    /// Paths of all tracks in the library.
    pub fn library_paths(&self) -> Vec<PathBuf> {
        self.library.tracks().iter().map(|t| t.path.clone()).collect()
    }

    /// Note that tempo or key of some track has become known or changed, so
    /// that a search filtering on them is worked out again.
    pub fn mark_facts_changed(&mut self) {
        self.results_stale = true;
    }

    /// Work out the search results: the words of the query against the
    /// library, then its `bpm:` and `key:` filters against what is known
    /// about each track, then, if only what goes with the playing deck is
    /// wanted, that; and put what is left in the list's order.
    fn run_search(&mut self, facts: &dyn Fn(&Path) -> TrackFacts) {
        let measured = |path: &Path| match facts(path) {
            TrackFacts::Known { bpm, key } => (bpm, key),
            _ => (None, None),
        };
        let query = Query::parse(&self.query);
        let mut results = self.library.search(&query.words);
        let playing = self.playing.filter(|_| self.fits);
        if query.has_filters() || playing.is_some() {
            results.retain(|&index| {
                let Some(track) = self.library.get(index) else {
                    return false;
                };
                let (bpm, key) = measured(&track.path);
                query.accepts(bpm, key.as_deref())
                    && playing.is_none_or(|playing| playing.goes_with(bpm, key.as_deref()))
            });
        }
        self.fits_by = playing.map(|playing| playing.told_apart_by());
        let Arrangement { results, groups, marks } = self.library.arrange(results, self.order, &measured);
        (self.results, self.groups, self.marks) = (results, groups, marks);
        self.results_stale = false;
        self.lay_out_rows();
    }

    /// Whether the list is narrowed down: by a search, or to what goes
    /// with the playing deck. What is left is shown in full then, nothing
    /// of it folded away.
    fn narrowed(&self) -> bool {
        !self.query.trim().is_empty() || self.fits_by.is_some()
    }

    /// Sort the list by something else. It starts at its top, folded.
    fn set_order(&mut self, order: Order) {
        if order == self.order {
            return;
        }
        self.order = order;
        self.update_settings(|settings| settings.library_order = order);
        self.folded = true;
        self.turned.clear();
        self.selected = 0;
        self.scroll_to_row = Some(0);
        self.results_stale = true;
    }

    /// Whether what is under a group's heading is listed: its tracks, or
    /// the headings of its albums.
    fn is_open(&self, group: usize) -> bool {
        self.narrowed()
            || self.groups.get(group).is_some_and(|g| self.folded == self.turned.contains(&g.key))
    }

    /// Whether the tracks of an album are listed under its heading.
    fn part_is_open(&self, group: usize, part: usize) -> bool {
        let part = self.groups.get(group).and_then(|g| g.parts.get(part));
        part.is_some_and(|part| self.folded == self.turned.contains(&part.key))
    }

    /// Work out the lines of the list from the groups and from what is
    /// folded away.
    fn lay_out_rows(&mut self) {
        let narrowed = self.narrowed();
        let mut rows = Vec::with_capacity(self.results.len() + self.groups.len());
        let mut group_rows = Vec::with_capacity(self.groups.len());
        let mut mark_rows = vec![None; self.marks.len()];
        let track = |&track: &usize| Row::Track(track);
        for (index, group) in self.groups.iter().enumerate() {
            group_rows.push(rows.len());
            if let Some(first) = mark_rows.get_mut(group.mark) {
                first.get_or_insert(rows.len());
            }
            let tracks = self.results.get(group.results.clone()).unwrap_or_default();
            if let (true, &[only]) = (narrowed, tracks) {
                rows.push(Row::Only(only));
                continue;
            }
            rows.push(Row::Heading(index));
            if !self.is_open(index) {
                continue;
            }
            // What a search finds is few: it is listed under the artist
            // without the albums' headings between.
            if narrowed || group.parts.is_empty() {
                rows.extend(tracks.iter().map(track));
                continue;
            }
            // The files in the artist's folder itself, then the albums.
            let directly = group.parts[0].results.start.saturating_sub(group.results.start);
            rows.extend(tracks.iter().take(directly).map(track));
            for (part, album) in group.parts.iter().enumerate() {
                rows.push(Row::Part(index, part));
                if self.part_is_open(index, part) {
                    rows.extend(self.results.get(album.results.clone()).unwrap_or_default().iter().map(track));
                }
            }
        }
        self.rows = rows;
        self.group_rows = group_rows;
        self.mark_rows = mark_rows;
        self.selected = self.selectable_near(self.selected);
    }

    /// Whether the keyboard can be on a row: on a track, and on a heading
    /// with nothing listed under it.
    fn can_select(&self, row: usize) -> bool {
        match self.rows.get(row) {
            Some(Row::Track(_) | Row::Only(_)) => true,
            Some(Row::Heading(group)) => !self.is_open(*group),
            Some(Row::Part(group, part)) => !self.part_is_open(*group, *part),
            None => false,
        }
    }

    /// The row nearest to `row` that the keyboard can be on: that row or
    /// one after it, else one before it.
    fn selectable_near(&self, row: usize) -> usize {
        let row = row.min(self.rows.len().saturating_sub(1));
        (row..self.rows.len())
            .find(|&r| self.can_select(r))
            .or_else(|| (0..row).rev().find(|&r| self.can_select(r)))
            .unwrap_or(0)
    }

    /// Move the keyboard's row by so many rows, past the headings it
    /// cannot be on; as far as the list goes if that is less.
    fn move_selection(&mut self, by: isize) {
        let Some(last) = self.rows.len().checked_sub(1) else {
            return;
        };
        let target = self.selected.saturating_add_signed(by).min(last);
        let mut onwards = target..=last;
        let mut back = (0..=target).rev();
        let found = if by >= 0 {
            onwards.find(|&r| self.can_select(r)).or_else(|| back.find(|&r| self.can_select(r)))
        } else {
            back.find(|&r| self.can_select(r)).or_else(|| onwards.find(|&r| self.can_select(r)))
        };
        if let Some(row) = found {
            self.selected = row;
        }
        self.scroll_to_selected = true;
    }

    /// The group a row belongs to: the one whose heading it is or is under.
    fn group_of(&self, row: usize) -> Option<usize> {
        self.group_rows.partition_point(|&heading| heading <= row).checked_sub(1)
    }

    /// The album a row is under: which group, and which of its parts.
    /// `None` for a row that is under no album's heading.
    fn part_of(&self, row: usize) -> Option<(usize, usize)> {
        let mut above = self.rows.get(..=row)?.iter().rev();
        let heading = above.find(|row| !matches!(row, Row::Track(_)))?;
        match *heading {
            Row::Part(group, part) => Some((group, part)),
            _ => None,
        }
    }

    /// The name of the album a track's row is under; empty for a row that
    /// is no track's, or is under no album's heading.
    fn album_above(&self, row: usize) -> &str {
        let album = match self.rows.get(row) {
            Some(Row::Track(_)) => self.part_of(row).and_then(|(g, p)| self.groups.get(g)?.parts.get(p)),
            _ => None,
        };
        album.map(|album| album.name.as_str()).unwrap_or_default()
    }

    /// The row of a heading that folds, if it is listed.
    fn row_of_fold(&self, fold: Fold) -> Option<usize> {
        match fold {
            Fold::Group(group) => self.group_rows.get(group).copied(),
            Fold::Part(group, part) => {
                let from = *self.group_rows.get(group)?;
                let to = self.group_rows.get(group + 1).copied().unwrap_or(self.rows.len());
                (from..to).find(|&row| self.rows[row] == Row::Part(group, part))
            }
        }
    }

    /// Fold away what is under a heading, or bring it back. The keyboard
    /// goes to the heading, or to the first row under it that it can be on.
    ///
    /// In a folded list, opening one heading folds the one that was open,
    /// an artist's as an album's: the list stays as short as it can be.
    /// An artist who has one album and nothing beside it is opened album
    /// and all. The heading stays where it is in the window, even if rows
    /// above it have gone; if what is under it does not all show from
    /// there, the list moves up just as far as it takes, at most until the
    /// heading is at the top.
    fn turn(&mut self, fold: Fold) {
        let (group, part) = match fold {
            Fold::Group(group) => (group, None),
            Fold::Part(group, part) => (group, Some(part)),
        };
        let Some(heading) = self.groups.get(group) else {
            return;
        };
        let (group_key, key, opening) = match part.map(|part| (part, heading.parts.get(part))) {
            None => (heading.key.clone(), heading.key.clone(), !self.is_open(group)),
            Some((part, Some(album))) => {
                (heading.key.clone(), album.key.clone(), !self.part_is_open(group, part))
            }
            Some((_, None)) => return,
        };
        if self.narrowed() {
            return;
        }
        let was_at = self.row_of_fold(fold);
        if !self.folded {
            // Everything is listed: this one is folded away, or back.
            if !self.turned.remove(&key) {
                self.turned.insert(key);
            }
        } else if part.is_some() {
            // The other albums of the artist fold.
            self.turned.retain(|open| *open == group_key);
            if opening {
                self.turned.insert(key);
            }
        } else {
            self.turned.clear();
            if opening {
                // One album and nothing else: no click of its own for it.
                if let [album] = heading.parts.as_slice()
                    && album.results == heading.results
                {
                    self.turned.insert(album.key.clone());
                }
                self.turned.insert(key);
            }
        }
        self.lay_out_rows();
        let (Some(was_at), Some(heading)) = (was_at, self.row_of_fold(fold)) else {
            return;
        };
        self.selected = self.selectable_near(heading);

        // How far down the window the heading was. One that was kept at
        // the top while its tracks went by counts as at the top.
        let down = was_at.saturating_sub(self.top_row);
        let mut top = heading.saturating_sub(down);
        if opening {
            // The rows under it now: to the next heading of its kind.
            let under = match fold {
                Fold::Group(group) => {
                    self.group_rows.get(group + 1).copied().unwrap_or(self.rows.len()) - heading - 1
                }
                Fold::Part(..) => {
                    let below = self.rows[heading + 1..].iter();
                    below.take_while(|row| matches!(row, Row::Track(_))).count()
                }
            };
            let (last, room) = (heading + under, self.rows_in_view.max(1));
            if last >= top + room {
                top = (last + 1 - room).min(heading);
            }
        }
        if top != self.top_row {
            self.scroll_to_row = Some(top);
        }
    }

    /// List only the headings, or all their tracks again. The list stays
    /// with the heading it is at.
    fn set_folded(&mut self, folded: bool) {
        let at = self.group_of(self.top_row);
        self.folded = folded;
        self.turned.clear();
        self.lay_out_rows();
        if let Some(&heading) = at.and_then(|group| self.group_rows.get(group)) {
            self.jump_to(heading);
        }
    }

    /// Bring a row to the top of the list, and the keyboard with it.
    fn jump_to(&mut self, row: usize) {
        self.scroll_to_row = Some(row);
        self.selected = self.selectable_near(row);
    }

    /// The row the strip beside the list goes to for one of its marks:
    /// that of the first heading under it, or under the next mark that has
    /// any, or under the last one before.
    fn row_of_mark(&self, mark: usize) -> Option<usize> {
        let mark = mark.min(self.mark_rows.len().checked_sub(1)?);
        (mark..self.mark_rows.len())
            .find_map(|m| self.mark_rows[m])
            .or_else(|| (0..mark).rev().find_map(|m| self.mark_rows[m]))
    }

    fn start_scan(&mut self, root: PathBuf, ctx: &egui::Context) {
        let progress = Arc::new(ScanProgress::default());
        let (tx, rx) = channel();
        let known: Vec<TrackMeta> =
            if self.library.root() == root { self.library.tracks().to_vec() } else { Vec::new() };
        let (thread_root, thread_progress, ctx) = (root.clone(), progress.clone(), ctx.clone());
        let index_file = self.paths.library_index();
        std::thread::spawn(move || {
            // Everything that takes time with a large library is done
            // here, not in a frame of the window: reading the folder,
            // writing the index, and making the library ready to search.
            let outcome = match scan(&thread_root, &known, &thread_progress) {
                Ok(tracks) => {
                    let index = Index { root: thread_root, tracks };
                    let index_error = index.save(&index_file).err().map(|e| format!("{e:#}"));
                    ScanOutcome { library: Ok(Library::new(index.root, index.tracks)), index_error }
                }
                Err(e) => ScanOutcome { library: Err(e.to_string()), index_error: None },
            };
            let _ = tx.send(outcome);
            ctx.request_repaint();
        });
        self.scan = Some(ScanJob { root, progress, result: rx });
    }

    /// Housekeeping: call once per frame.
    pub fn poll(&mut self) {
        if self.missing_checked.is_none_or(|at| at.elapsed() >= MISSING_CHECK_EVERY) {
            self.missing_checked = Some(Instant::now());
            self.missing = self
                .playlists
                .iter()
                .flat_map(|p| p.list.entries())
                .filter(|path| !path.exists())
                .cloned()
                .collect();
        }

        // Take in the result of a finished scan.
        let Some(job) = &self.scan else {
            return;
        };
        let outcome = match job.result.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                // The scan ended without a result: it has failed in a way
                // it should not. Say so, and stop showing it as running.
                self.scan = None;
                self.notice = Some("Reading the music folder failed; press Rescan to try again".into());
                return;
            }
        };
        let root = job.root.clone();
        self.scan = None;
        match outcome.library {
            Ok(library) => {
                if let Some(error) = outcome.index_error {
                    self.notice = Some(error);
                }
                self.set_library(library);
            }
            // The disk is not plugged in, perhaps. What is known about
            // its tracks from last time stays, on screen and on disk.
            Err(error) => {
                self.notice =
                    Some(format!("Cannot read the music folder {}: {error}", root.display()));
            }
        }
    }

    pub fn is_scanning(&self) -> bool {
        self.scan.is_some()
    }

    /// What was chosen in a file dialog the browser asked for.
    pub fn answer(&mut self, asked: Asked, chosen: PathBuf, ctx: &egui::Context) {
        match asked {
            Asked::MusicFolder => self.set_music_folder(chosen, ctx),
            Asked::PlaylistToOpen(index) if index < self.playlists.len() => {
                match playlist::read(&chosen) {
                    Ok(entries) => {
                        self.remember_for_undo(index);
                        self.playlists[index].list = Playlist::from_entries(entries);
                        self.save_playlist(index);
                    }
                    Err(e) => self.playlists[index].error = Some(format!("{e:#}")),
                }
            }
            Asked::PlaylistCopy(index) if index < self.playlists.len() => {
                self.playlists[index].error = self.write_playlist(index, &chosen).err();
            }
            _ => {}
        }
    }

    /// Keep a playlist as it is now, for "Undo" in its menu: before it is
    /// cleared, replaced, sorted or has an entry removed.
    fn remember_for_undo(&mut self, index: usize) {
        self.playlists[index].undo = Some(self.playlists[index].list.clone());
    }

    /// Make `folder` the music folder, from now on.
    pub fn set_music_folder(&mut self, folder: PathBuf, ctx: &egui::Context) {
        self.folder_for_this_run = None;
        self.update_settings(|settings| settings.music_folder = Some(folder.clone()));
        self.set_library(Library::default());
        self.start_scan(folder, ctx);
    }

    /// Text was typed while the cursor was in no field: it is a search.
    pub fn type_ahead(&mut self, text: &str) {
        self.query.push_str(text);
        self.focus_search = true;
        self.selected = 0;
        self.scroll_to_selected = true;
        self.results_stale = true;
    }

    /// The folder the library is built from.
    pub fn music_folder(&self) -> Option<PathBuf> {
        self.folder_for_this_run.clone().or_else(|| self.settings.music_folder.clone())
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    /// Change the settings; they are written to their file if that
    /// changed anything, which is what is returned.
    pub fn update_settings(&mut self, change: impl FnOnce(&mut Settings)) -> bool {
        let before = self.settings.clone();
        change(&mut self.settings);
        let changed = self.settings != before;
        if changed {
            let file = self.paths.settings_file();
            // A file that could not be understood is not simply written
            // over: what was in it is kept next to it.
            let aside = std::mem::take(&mut self.settings_unreadable)
                .then(|| djane_files::set_aside(&file))
                .flatten();
            match self.settings.save(&file) {
                Ok(()) => {
                    self.notice = aside.map(|aside| {
                        format!("The settings file that could not be read is kept as {}", aside.display())
                    })
                }
                Err(e) => self.notice = Some(format!("{e:#}")),
            }
        }
        changed
    }

    /// A track's name for display: from the library when it is known there.
    pub fn name_of(&self, path: &Path) -> String {
        self.library.by_path(path).map(|m| m.display_name()).unwrap_or_else(|| file_stem(path))
    }

    fn duration_of(&self, path: &Path) -> Option<f32> {
        self.library.by_path(path).map(|m| m.duration_s).filter(|d| *d > 0.0)
    }

    /// The path a dragged item stands for.
    pub fn path_of(&self, item: &DragItem) -> Option<PathBuf> {
        match item {
            DragItem::Track(path) => Some(path.clone()),
            DragItem::Entry { list, index } => {
                self.playlists.get(*list)?.list.entries().get(*index).cloned()
            }
        }
    }

    /// Note that a dragged item was put on a deck: if it is an entry of that
    /// deck's own playlist, it becomes the playlist's current entry.
    pub fn mark_loaded(&mut self, deck: DeckId, item: &DragItem) {
        if let DragItem::Entry { list, index } = item
            && *list == deck.index()
        {
            self.playlists[*list].list.set_current(Some(*index));
        }
    }

    /// Move a deck's playlist on to its next entry and return that entry.
    pub fn advance(&mut self, deck: DeckId) -> Option<PathBuf> {
        let list = &mut self.playlists[deck.index()].list;
        let next = list.next_index()?;
        list.set_current(Some(next));
        Some(list.entries()[next].clone())
    }

    fn save_playlist(&mut self, index: usize) {
        let file = self.playlists[index].file.clone();
        // A playlist file that could not be read is kept next to the new
        // one, not written over.
        if std::mem::take(&mut self.playlists[index].unreadable) {
            djane_files::set_aside(&file);
        }
        self.playlists[index].error = self.write_playlist(index, &file).err();
    }

    fn write_playlist(&self, index: usize, file: &Path) -> Result<(), String> {
        playlist::write(file, self.playlists[index].list.entries(), |path| {
            let meta = self.library.by_path(path)?;
            Some(EntryInfo { duration_s: meta.duration_s, name: meta.display_name() })
        })
        .map_err(|e| format!("{e:#}"))
    }

    fn add_to_playlist(&mut self, index: usize, path: PathBuf) {
        self.playlists[index].list.push(path);
        self.save_playlist(index);
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, view: &View) -> Vec<Request> {
        // A list of what goes with the playing deck follows the deck.
        self.playing = view.reference;
        let fits_by = self.playing.filter(|_| self.fits).map(|playing| playing.told_apart_by());
        if fits_by != self.fits_by {
            self.results_stale = true;
        }
        if self.results_stale {
            self.run_search(view.facts);
        }
        let mut requests = Vec::new();
        let spacing = ui.spacing().item_spacing.x;
        let (width, height) = (ui.available_width(), ui.available_height());
        let column = Layout::top_down(Align::Min);

        if self.wide {
            // The playlists one above the other, as wide as they are
            // otherwise; the library has the rest.
            let side = ((width - 2.0 * spacing) * 0.29).floor();
            let library = width - side - spacing;
            let each = ((height - spacing) / 2.0).floor();
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(vec2(side, height), column, |ui| {
                    for index in 0..self.playlists.len() {
                        if index > 0 {
                            // (With the usual gap between rows: `spacing`.)
                            ui.add_space(spacing - ui.spacing().item_spacing.y);
                        }
                        ui.allocate_ui_with_layout(vec2(side, each), column, |ui| {
                            self.playlist_panel(ui, index, view, &mut requests);
                        });
                    }
                });
                ui.allocate_ui_with_layout(vec2(library, height), column, |ui| {
                    self.library_panel(ui, view, &mut requests);
                });
            });
        } else {
            let side = ((width - 2.0 * spacing) * 0.29).floor();
            let middle = width - 2.0 * side - 2.0 * spacing;
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(vec2(side, height), column, |ui| {
                    self.playlist_panel(ui, 0, view, &mut requests);
                });
                ui.allocate_ui_with_layout(vec2(middle, height), column, |ui| {
                    self.library_panel(ui, view, &mut requests);
                });
                ui.allocate_ui_with_layout(vec2(side, height), column, |ui| {
                    self.playlist_panel(ui, 1, view, &mut requests);
                });
            });
        }

        self.drag_label(ui.ctx());
        requests
    }

    /// While something is being dragged, show its name next to the pointer.
    fn drag_label(&self, ctx: &egui::Context) {
        let Some(item) = egui::DragAndDrop::payload::<DragItem>(ctx) else {
            return;
        };
        let (Some(path), Some(pointer)) = (self.path_of(&item), ctx.pointer_latest_pos()) else {
            return;
        };
        egui::Area::new(egui::Id::new("drag-label"))
            .order(egui::Order::Tooltip)
            .interactable(false)
            .fixed_pos(pointer + vec2(14.0, 10.0))
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| ui.label(self.name_of(&path)));
            });
    }

    fn library_panel(&mut self, ui: &mut egui::Ui, view: &View, requests: &mut Vec<Request>) {
        crate::theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_height(ui.available_height());

            ui.horizontal(|ui| {
                self.fold_button(ui);
                ui.label(RichText::new("Library").strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    self.more_menu(ui, requests);
                    self.wide_button(ui);
                    self.sort_menu(ui);
                    self.fits_button(ui);
                    ui.weak(found_of(self.results.len(), self.library.len())).on_hover_text(format!(
                        "{} tracks, {} {}",
                        grouped(self.results.len()),
                        grouped(self.groups.len()),
                        headings_of(self.order)
                    ));
                    self.search_field(ui, view);
                });
            });

            self.library_status(ui);
            self.audition_strip(ui, view, requests);
            ui.separator();
            self.result_rows(ui, view, requests);
        });
    }

    /// What is seldom needed: the music folder, looking through it again,
    /// and measuring every track.
    fn more_menu(&mut self, ui: &mut egui::Ui, requests: &mut Vec<Request>) {
        ui.menu_button("More", |ui| {
            if ui.button("Music folder…").on_hover_text("Choose the music folder").clicked() {
                requests.push(Request::Ask(Asked::MusicFolder));
                ui.close();
            }
            let can_rescan = self.music_folder().is_some() && self.scan.is_none();
            if ui
                .add_enabled(can_rescan, egui::Button::new("Rescan"))
                .on_hover_text("Look for new and changed files")
                .clicked()
                && let Some(root) = self.music_folder()
            {
                self.start_scan(root, ui.ctx());
                ui.close();
            }
            ui.separator();
            if ui
                .add_enabled(!self.library.is_empty(), egui::Button::new("Analyse all"))
                .on_hover_text(
                    "Measure tempo and key of every track in the library, in the \
                     background. This writes a small hidden file next to each track \
                     and can take a while: about a second per track.",
                )
                .clicked()
            {
                requests.push(Request::AnalyseAll);
                ui.close();
            }
        });
    }

    /// The switch that gives the library most of the window.
    fn wide_button(&mut self, ui: &mut egui::Ui) {
        if ui
            .add(egui::Button::new("Wide").selected(self.wide))
            .on_hover_text(
                "Give the library most of the window's width, with the two playlists one \
                 above the other beside it",
            )
            .clicked()
        {
            self.set_wide(!self.wide);
        }
    }

    fn set_wide(&mut self, wide: bool) {
        self.wide = wide;
        self.update_settings(|settings| settings.library_wide = wide);
    }

    /// What the list is sorted by.
    fn sort_menu(&mut self, ui: &mut egui::Ui) {
        let mut chosen = None;
        ui.menu_button("Sort", |ui| {
            for order in Order::ALL {
                let (name, hint) = name_and_hint(order);
                if ui.selectable_label(order == self.order, name).on_hover_text(hint).clicked() {
                    chosen = Some(order);
                    ui.close();
                }
            }
        })
        .response
        .on_hover_text(format!("What the list is sorted by: now {}", name_and_hint(self.order).0));
        if let Some(order) = chosen {
            self.set_order(order);
        }
    }

    /// The switch that keeps only what goes with the playing deck.
    fn fits_button(&mut self, ui: &mut egui::Ui) {
        let mut hint = "Keep only the tracks that go with the deck that is playing: their tempo \
                        can be met within the pitch range, and their key mixes with its key. \
                        Tracks that have not been analysed are left out."
            .to_string();
        if self.fits && self.playing.is_none() {
            hint += "\n\nNo deck is playing now: nothing is left out until one does.";
        }
        if ui.add(egui::Button::new("Fits").selected(self.fits)).on_hover_text(hint).clicked() {
            self.fits = !self.fits;
            self.selected = 0;
            self.scroll_to_row = Some(0);
            self.results_stale = true;
        }
    }

    /// The mark in front of the panel's title: lists only the headings, or
    /// all their tracks again.
    fn fold_button(&mut self, ui: &mut egui::Ui) {
        let narrowed = self.narrowed();
        let (rect, response) = ui.allocate_exact_size(vec2(14.0, 16.0), Sense::click());
        let colour = if narrowed {
            ui.visuals().weak_text_color().gamma_multiply(0.5)
        } else if response.hovered() {
            ui.visuals().strong_text_color()
        } else {
            ui.visuals().text_color()
        };
        paint_fold_mark(ui.painter(), rect.center(), !self.folded || narrowed, colour);
        let clicked = response.clicked();
        let headings = headings_of(self.order);
        response.on_hover_text(if narrowed {
            format!("What a search finds is listed in full: clear the search to list only the {headings}")
        } else if self.folded {
            "List all tracks again".to_string()
        } else {
            format!("List only the {headings}; click one to see what is under it")
        });
        if clicked && !narrowed {
            self.set_folded(!self.folded);
        }
    }

    fn search_field(&mut self, ui: &mut egui::Ui, view: &View) {
        let field = egui::TextEdit::singleline(&mut self.query)
            .hint_text("Search…  also bpm:120-128  key:8A  (⌘F)")
            .desired_width(ui.available_width());
        let response = ui.add(field);

        let find = KeyboardShortcut::new(Modifiers::COMMAND, Key::F);
        if ui.input_mut(|i| i.consume_shortcut(&find)) {
            response.request_focus();
        }
        // Text typed elsewhere has been added to the query: carry on here.
        if std::mem::take(&mut self.focus_search) {
            response.request_focus();
            let mut state = egui::TextEdit::load_state(ui.ctx(), response.id).unwrap_or_default();
            let end = egui::text::CCursor::new(self.query.chars().count());
            state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
            state.store(ui.ctx(), response.id);
        }
        if response.changed() {
            self.selected = 0;
            self.scroll_to_selected = true;
            self.run_search(view.facts);
        }

        // With the cursor in the field: arrows move through the results,
        // Enter adds the selected track to playlist A, Shift+Enter to B.
        // On a heading whose tracks are folded away, Enter brings them
        // back.
        let entered = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        if entered {
            let deck = if ui.input(|i| i.modifiers.shift) { 1 } else { 0 };
            if let Some(path) = self.selected_path() {
                self.add_to_playlist(deck, path);
            } else {
                match self.rows.get(self.selected).copied() {
                    Some(Row::Heading(group)) => self.turn(Fold::Group(group)),
                    Some(Row::Part(group, part)) => self.turn(Fold::Part(group, part)),
                    _ => {}
                }
            }
            response.request_focus();
        }
        if response.has_focus() {
            let pressed = |key: Key| ui.input(|i| i.key_pressed(key));
            // A page is what is in view, less the heading kept at the top
            // and a row to see where one came from.
            let page = self.rows_in_view.saturating_sub(2).max(1) as isize;
            let mut by = None;
            for (key, rows) in [
                (Key::ArrowDown, 1),
                (Key::ArrowUp, -1),
                (Key::PageDown, page),
                (Key::PageUp, -page),
            ] {
                if pressed(key) {
                    by = Some(rows);
                }
            }
            // Home and End are the text's while there is some to move in.
            if self.query.is_empty() {
                if pressed(Key::Home) {
                    by = Some(isize::MIN);
                }
                if pressed(Key::End) {
                    by = Some(isize::MAX);
                }
            }
            if let Some(by) = by {
                self.move_selection(by);
            }
        }
    }

    /// The track the keyboard is on, if it is on one.
    fn selected_path(&self) -> Option<PathBuf> {
        let (Row::Track(index) | Row::Only(index)) = *self.rows.get(self.selected)? else {
            return None;
        };
        Some(self.library.get(index)?.path.clone())
    }

    fn library_status(&mut self, ui: &mut egui::Ui) {
        if let Some(message) = &self.notice {
            ui.colored_label(ui.visuals().error_fg_color, message);
        }
        if self.music_folder().is_none() {
            ui.label("No music folder yet. Press Folder… to choose the folder your music is in.");
        } else if let Some(job) = &self.scan {
            let total = job.progress.total.load(Ordering::Relaxed);
            let done = job.progress.done.load(Ordering::Relaxed);
            ui.horizontal(|ui| {
                ui.spinner();
                if total == 0 {
                    ui.label("Looking for audio files…");
                } else {
                    ui.label(format!("Reading tags: {done} of {total}"));
                }
            });
        } else if self.library.is_empty() {
            ui.label("No MP3 files found in the music folder.");
        }
    }

    fn audition_strip(&mut self, ui: &mut egui::Ui, view: &View, requests: &mut Vec<Request>) {
        if view.audition.is_none() && view.audition_loading.is_none() {
            return;
        }
        ui.horizontal(|ui| {
            ui.label("🎧");
            if let Some(path) = view.audition_loading {
                ui.spinner();
                ui.label(format!("Loading {}…", self.name_of(path)));
            } else if let Some(audition) = &view.audition {
                if ui.button("Stop").clicked() {
                    requests.push(Request::StopAudition);
                }
                ui.monospace(format!(
                    "{} / {}",
                    clock(audition.position_s),
                    clock(audition.duration_s)
                ));
                let mut position = audition.position_s;
                ui.spacing_mut().slider_width = (ui.available_width() * 0.35).max(60.0);
                let slider =
                    egui::Slider::new(&mut position, 0.0..=audition.duration_s).show_value(false);
                if ui.add(slider).on_hover_text("Move through the track").changed() {
                    requests.push(Request::SeekAudition(position));
                }
                ui.add(egui::Label::new(audition.name).truncate());
            }
        });
        if !view.cue_available {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "Previews play on outputs 3/4, which this device or routing does not have.",
            );
        }
    }

    /// The list, and the strip of marks beside it.
    fn result_rows(&mut self, ui: &mut egui::Ui, view: &View, requests: &mut Vec<Request>) {
        let (width, height) = (ui.available_width(), ui.available_height());
        // As wide as its widest mark: a letter, or a tempo of three figures.
        let font = TextStyle::Small.resolve(ui.style());
        let widest = self.marks.iter().map(|mark| {
            ui.painter().layout_no_wrap(mark.clone(), font.clone(), Color32::WHITE).size().x.ceil() + 4.0
        });
        let strip = widest.fold(MARK_STRIP_WIDTH, f32::max);
        ui.horizontal_top(|ui| {
            // The strip stands close to the list's scroll bar.
            let spacing = std::mem::replace(&mut ui.spacing_mut().item_spacing.x, 3.0);
            let list = vec2((width - strip - 3.0).max(0.0), height);
            ui.allocate_ui_with_layout(list, Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.x = spacing;
                self.list(ui, view, requests);
            });
            self.mark_strip(ui, vec2(strip, height.max(0.0)));
        });
    }

    fn list(&mut self, ui: &mut egui::Ui, view: &View, requests: &mut Vec<Request>) {
        let row_pitch = ROW_HEIGHT + ui.spacing().item_spacing.y;
        let mut area =
            egui::ScrollArea::vertical().id_salt("library-rows").auto_shrink([false, false]);
        let to_selected = std::mem::take(&mut self.scroll_to_selected);
        if let Some(row) = self.scroll_to_row.take() {
            area = area.vertical_scroll_offset(row as f32 * row_pitch);
        } else if to_selected {
            // Keep the selected row a few rows below the top.
            let offset = (self.selected as f32 - 3.0).max(0.0) * row_pitch;
            area = area.vertical_scroll_offset(offset);
        }

        let columns = Columns::of(ui);
        let mut add: Option<(usize, PathBuf)> = None;
        let mut select: Option<usize> = None;
        let mut turn: Option<Fold> = None;
        let output = area.show_rows(ui, ROW_HEIGHT, self.rows.len(), |ui, rows| {
            for row in rows {
                let (index, only) = match self.rows[row] {
                    Row::Heading(group) => {
                        let size = vec2(ui.available_width(), ROW_HEIGHT);
                        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
                        let state = (row == self.selected, response.hovered());
                        self.paint_heading(ui, ui.painter(), rect, Fold::Group(group), state, "");
                        if response.clicked() {
                            turn = Some(Fold::Group(group));
                        }
                        continue;
                    }
                    Row::Part(group, part) => {
                        let size = vec2(ui.available_width(), ROW_HEIGHT);
                        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
                        let state = (row == self.selected, response.hovered());
                        self.paint_heading(ui, ui.painter(), rect, Fold::Part(group, part), state, "");
                        if response.clicked() {
                            turn = Some(Fold::Part(group, part));
                        }
                        continue;
                    }
                    Row::Track(index) => (index, false),
                    Row::Only(index) => (index, true),
                };
                // Under an album's heading, as far in as the album's name.
                let album = if only { None } else { self.part_of(row) };
                let indent = TRACK_INDENT + if album.is_some() { PART_INDENT } else { 0.0 };
                let Some(meta) = self.library.get(index) else {
                    continue;
                };
                let previewing = view.audition.as_ref().is_some_and(|a| a.path == meta.path);
                let background = reserve_background(ui);
                let inner = row_layout(ui, |ui| {
                    for (deck, letter) in [(1usize, "B"), (0, "A")] {
                        let button = egui::Button::new(
                            RichText::new(letter).strong().color(view.deck_colours[deck]),
                        )
                        .small();
                        if ui
                            .add(button)
                            .on_hover_text(format!("Add to playlist {letter}"))
                            .clicked()
                        {
                            add = Some((deck, meta.path.clone()));
                        }
                    }
                    if ui
                        .add(egui::Button::new("🎧").small().selected(previewing))
                        .on_hover_text("Preview on the headphones")
                        .clicked()
                    {
                        requests.push(Request::Audition(meta.path.clone()));
                    }
                    let length = short_clock(meta.duration_s);
                    let facts = (view.facts)(&meta.path);
                    figures(ui, &columns, &length, facts, view.reference.as_ref());

                    let name = self.name_in_row(ui, row, meta, only, album.is_some());
                    name_label(ui, name, indent)
                });
                if inner.inner.clicked() {
                    select = Some(row);
                }
                inner.inner.dnd_set_drag_payload(DragItem::Track(meta.path.clone()));
                let rect = inner.response.rect;
                if row == self.selected {
                    fill_background(ui, background, rect, ui.visuals().selection.bg_fill);
                } else if only {
                    // The band of a heading: the line is one, too.
                    ui.painter().set(background, egui::Shape::rect_filled(rect, 3.0, HEADING));
                }
            }
        });

        // Where the list is, for the strip of letters and the keyboard.
        let (inner, offset) = (output.inner_rect, output.state.offset.y);
        self.top_row = (offset / row_pitch).floor().max(0.0) as usize;
        self.rows_in_view = (inner.height() / row_pitch).floor().max(0.0) as usize;

        // The heading whose tracks are at the top of the list stays there
        // while they go by underneath, until the next heading arrives and
        // pushes it out. With an artist's it says which album the tracks
        // below it are of, once that album's own heading has gone by.
        if offset > 0.0
            && let Some(group) = self.group_of(self.top_row)
            && let Some(Row::Heading(_)) = self.group_rows.get(group).and_then(|&row| self.rows.get(row))
        {
            let mut top = inner.top();
            if let Some(&next) = self.group_rows.get(group + 1) {
                top = top.min(inner.top() + (next as f32 - 1.0) * row_pitch - offset);
            }
            let rect = Rect::from_min_size(pos2(inner.left(), top), vec2(inner.width(), ROW_HEIGHT));
            let response =
                ui.interact(rect.intersect(inner), ui.id().with("heading-at-the-top"), Sense::click());
            let painter = ui.painter_at(inner.expand2(vec2(3.0, 0.0)));
            // Nothing of the rows underneath shows through.
            let cover = Rect::from_min_max(pos2(inner.left() - 3.0, inner.top()), rect.max);
            painter.rect_filled(cover, 0.0, crate::theme::CARD);
            let album = self.album_above(self.top_row + 1);
            self.paint_heading(ui, &painter, rect, Fold::Group(group), (false, response.hovered()), album);
            if response.clicked() {
                turn = Some(Fold::Group(group));
            }
        }

        if let Some(row) = select {
            self.selected = row;
        }
        if let Some((deck, path)) = add {
            self.add_to_playlist(deck, path);
        }
        if let Some(fold) = turn {
            self.turn(fold);
        }
    }

    /// What a track's row says of it. What the headings above say already
    /// is left out. By artist: the title, and after it, more quietly,
    /// whose it is if the folder's name does not say so (a folder of many
    /// artists), and the album where the track is not under an album's
    /// heading. By album: the title, and whose it is where the heading
    /// does not say. Elsewhere, and where a track has no heading above it,
    /// artist and title, and the album.
    fn name_in_row(
        &self,
        ui: &egui::Ui,
        row: usize,
        meta: &TrackMeta,
        only: bool,
        under_album: bool,
    ) -> LayoutJob {
        let font = TextStyle::Body.resolve(ui.style());
        let visuals = ui.visuals();
        let usual = TextFormat::simple(font.clone(), visuals.text_color());
        let quiet = TextFormat::simple(font.clone(), visuals.weak_text_color());
        let under = if only { None } else { Some(self.order) };
        let heading = self.group_of(row).and_then(|group| self.groups.get(group));

        let mut name = LayoutJob::default();
        let mut after: Vec<&str> = Vec::new();
        match under {
            Some(Order::Artist) => {
                let folder = heading.map(|heading| heading.name.as_str()).unwrap_or_default();
                if !normalize(folder).contains(&normalize(&meta.artist)) {
                    after.push(&meta.artist);
                }
                if !under_album {
                    after.push(&meta.album);
                }
            }
            Some(Order::Album) => {
                if heading.is_none_or(|heading| heading.detail != meta.artist) {
                    after.push(&meta.artist);
                }
            }
            _ => {
                if !meta.artist.is_empty() {
                    // A line that is its own heading has the artist as one.
                    let colour = if only { visuals.strong_text_color() } else { visuals.text_color() };
                    name.append(&meta.artist, 0.0, TextFormat::simple(font, colour));
                    name.append(" – ", 0.0, usual.clone());
                }
                after.push(&meta.album);
            }
        }
        name.append(&meta.title_or_file_name(), 0.0, usual);
        after.retain(|text| !text.is_empty());
        if !after.is_empty() {
            name.append(&after.join("  ·  "), 10.0, quiet);
        }
        name
    }

    /// A heading: the mark that says whether what is under it is listed,
    /// the name, and how many tracks there are under it (of what the
    /// search found). An album's heading stands in from the left under its
    /// artist's, on a quieter band. `state` is whether the keyboard is on
    /// it and whether the pointer is; `also` is put after the name, more
    /// quietly.
    fn paint_heading(
        &self,
        ui: &egui::Ui,
        painter: &egui::Painter,
        rect: Rect,
        fold: Fold,
        (selected, hovered): (bool, bool),
        also: &str,
    ) {
        let visuals = ui.visuals();
        // The name, what goes with it, the number of tracks, and whether
        // it is an album's heading.
        let (name, detail, count, album) = match fold {
            Fold::Group(group) => {
                let Some(heading) = self.groups.get(group) else {
                    return;
                };
                (heading.name.as_str(), heading.detail.as_str(), heading.results.len(), false)
            }
            Fold::Part(group, part) => {
                let Some(heading) = self.groups.get(group).and_then(|g| g.parts.get(part)) else {
                    return;
                };
                (heading.name.as_str(), "", heading.results.len(), true)
            }
        };
        let open = match fold {
            Fold::Group(group) => self.is_open(group),
            Fold::Part(group, part) => self.part_is_open(group, part),
        };
        let rect = if album { rect.with_min_x(rect.left() + PART_INDENT) } else { rect };
        let can_fold = !self.narrowed();
        let fill = if selected {
            visuals.selection.bg_fill
        } else if hovered && can_fold {
            visuals.widgets.hovered.bg_fill
        } else if album {
            PART
        } else {
            HEADING
        };
        painter.rect_filled(rect, 3.0, fill);
        if can_fold {
            let mark = pos2(rect.left() + 10.0, rect.center().y);
            paint_fold_mark(painter, mark, open, visuals.text_color());
        }

        let count = painter.text(
            pos2(rect.right() - 8.0, rect.center().y),
            Align2::RIGHT_CENTER,
            grouped(count),
            TextStyle::Small.resolve(ui.style()),
            visuals.weak_text_color(),
        );
        let (name, colour) = if name.is_empty() {
            (nameless(self.order), visuals.weak_text_color())
        } else if album {
            (name, visuals.text_color())
        } else {
            (name, visuals.strong_text_color())
        };
        let left = rect.left() + TRACK_INDENT;
        let font = TextStyle::Body.resolve(ui.style());
        let mut job = LayoutJob::default();
        job.append(name, 0.0, TextFormat::simple(font.clone(), colour));
        for quiet in [detail, also] {
            if !quiet.is_empty() {
                job.append(quiet, 10.0, TextFormat::simple(font.clone(), visuals.weak_text_color()));
            }
        }
        job.wrap = TextWrapping::truncate_at_width((count.left() - 8.0 - left).max(0.0));
        let galley = painter.layout_job(job);
        painter.galley(pos2(left, rect.center().y - galley.size().y / 2.0), galley, colour);
    }

    /// The strip of marks beside the list: `#` and A to Z for names, the
    /// years, the tempos, the keys' numbers. A click or a drag along it
    /// brings the first heading under a mark to the top of the list, and
    /// the mark the list is at is lit.
    fn mark_strip(&mut self, ui: &mut egui::Ui, size: egui::Vec2) {
        let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        let count = self.marks.len();
        if rect.height() < MARK_HEIGHT || count == 0 {
            return;
        }
        // Spread over the height of the list; a few marks stand together
        // at its top.
        let step = (rect.height() / count as f32).min(MARK_STEP);
        // Where they do not all fit, every second or third mark is
        // written and the others are dots. Letters are counted from A, so
        // that it is A, C, E that are written.
        let every = (MARK_HEIGHT / step).ceil().max(1.0) as usize;
        let first = usize::from(self.marks[0] == "#") % every;
        let at = self.group_of(self.top_row).and_then(|g| self.groups.get(g)).map(|g| g.mark);
        let visuals = ui.visuals();
        let font = TextStyle::Small.resolve(ui.style());
        let painter = ui.painter();
        for (mark, label) in self.marks.iter().enumerate() {
            let centre = pos2(rect.center().x, rect.top() + (mark as f32 + 0.5) * step);
            let here = at == Some(mark);
            // The mark the list is at is always written, and so that it
            // can be read its neighbours are not.
            let beside = at.is_some_and(|at| at.abs_diff(mark) == 1);
            let written = every == 1 || here || (mark % every == first && !beside);
            let colour = if here {
                visuals.strong_text_color()
            } else if self.mark_rows.get(mark).is_some_and(|row| row.is_some()) {
                visuals.text_color()
            } else {
                // Nothing under this mark (in what the search found).
                visuals.weak_text_color().gamma_multiply(0.5)
            };
            if here {
                let lit = Rect::from_center_size(centre, vec2(rect.width(), step.max(MARK_HEIGHT + 1.0)));
                painter.rect_filled(lit, 3.0, visuals.selection.bg_fill);
            }
            if written {
                painter.text(centre, Align2::CENTER_CENTER, label, font.clone(), colour);
            } else {
                painter.circle_filled(centre, 1.0, colour);
            }
        }

        let pressed = response.is_pointer_button_down_on() || response.clicked();
        if pressed && let Some(pointer) = response.interact_pointer_pos() {
            let mark = ((pointer.y - rect.top()) / step).floor().max(0.0) as usize;
            if let Some(row) = self.row_of_mark(mark) {
                self.jump_to(row);
            }
        }
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Go to a place in the list: click, or drag along");
    }

    fn playlist_panel(
        &mut self,
        ui: &mut egui::Ui,
        index: usize,
        view: &View,
        requests: &mut Vec<Request>,
    ) {
        let deck = self.playlists[index].deck;
        let colour = view.deck_colours[index];
        let mut edits: Vec<Edit> = Vec::new();

        let frame = crate::theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_height(ui.available_height());
            // What is switched on lights up in the deck's colour.
            crate::theme::light_up_in(ui, colour);

            ui.horizontal(|ui| {
                let title = format!("Playlist {}", deck.letter());
                ui.label(RichText::new(title).strong().color(colour));
                ui.weak(format!("{}", self.playlists[index].list.len()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    self.playlist_menu(ui, index, view, requests);
                    let has_next = self.playlists[index].list.next_index().is_some();
                    let free = !view.deck_playing[index];
                    if ui
                        .add_enabled(has_next && free, egui::Button::new("Load next"))
                        .on_hover_text(format!("Put the next entry on deck {}", deck.letter()))
                        .on_disabled_hover_text(if free {
                            "There is no next entry".to_string()
                        } else {
                            format!("Deck {} is playing: stop it to load another track", deck.letter())
                        })
                        .clicked()
                    {
                        requests.push(Request::LoadNext(deck));
                    }
                    let auto = &mut self.playlists[index].auto_load;
                    if ui
                        .add(egui::Button::new("Auto").selected(*auto))
                        .on_hover_text(
                            "When the deck's track has played to its end, load the next entry \
                             (it does not start by itself)",
                        )
                        .clicked()
                    {
                        *auto = !*auto;
                    }
                });
            });
            if let Some(message) = &self.playlists[index].error {
                ui.colored_label(ui.visuals().error_fg_color, message);
            }
            ui.separator();

            egui::ScrollArea::vertical()
                .id_salt(("playlist-rows", index))
                .auto_shrink([false, false])
                // Only the rows in view are laid out: a long list costs no
                // more per frame than a short one.
                .show_rows(ui, ROW_HEIGHT, self.playlists[index].list.len(), |ui, rows| {
                    if self.playlists[index].list.is_empty() {
                        ui.weak("Empty. Add tracks from the library with the A and B buttons, or drag them here.");
                    }
                    self.playlist_rows(ui, index, view, requests, &mut edits, rows);
                });
        });

        // A drop that no row took lands at the end of the list.
        if let Some(item) = frame.response.dnd_release_payload::<DragItem>() {
            let before = self.playlists[index].list.len();
            edits.push(Edit::Drop { item: (*item).clone(), before });
        }
        self.apply_edits(index, edits);
    }

    fn playlist_rows(
        &mut self,
        ui: &mut egui::Ui,
        index: usize,
        view: &View,
        requests: &mut Vec<Request>,
        edits: &mut Vec<Edit>,
        rows: std::ops::Range<usize>,
    ) {
        let deck = self.playlists[index].deck;
        let colour = view.deck_colours[index];
        let current = self.playlists[index].list.current();
        let next = self.playlists[index].list.next_index();
        let free = !view.deck_playing[index];
        let mut load: Option<usize> = None;
        let columns = Columns::of(ui);

        let entries = self.playlists[index].list.entries().iter().enumerate();
        for (row, path) in entries.skip(rows.start).take(rows.len()) {
            let previewing = view.audition.as_ref().is_some_and(|a| a.path == path.as_path());
            let background = reserve_background(ui);
            let inner = row_layout(ui, |ui| {
                if ui.add(egui::Button::new("×").small()).on_hover_text("Remove from the playlist").clicked() {
                    edits.push(Edit::Remove(row));
                }
                if ui
                    .add(egui::Button::new("🎧").small().selected(previewing))
                    .on_hover_text("Preview on the headphones")
                    .clicked()
                {
                    requests.push(Request::Audition(path.clone()));
                }
                if ui
                    .add_enabled(free, egui::Button::new("Load").small())
                    .on_hover_text(format!("Put on deck {}", deck.letter()))
                    .on_disabled_hover_text(format!(
                        "Deck {} is playing: stop it to load another track",
                        deck.letter()
                    ))
                    .clicked()
                {
                    load = Some(row);
                }
                let length = self.duration_of(path).map(short_clock).unwrap_or_default();
                figures(ui, &columns, &length, (view.facts)(path), view.reference.as_ref());

                let mut name = RichText::new(format!("{}  {}", row + 1, self.name_of(path)));
                if current == Some(row) {
                    name = name.strong().color(colour);
                } else if self.missing.contains(path) {
                    name = name.strikethrough().weak();
                }
                name_label(ui, name, 0.0)
            });

            let label = inner.inner;
            // (The app turns it away if the deck is playing, and says so.)
            if label.double_clicked() {
                load = Some(row);
            }
            label.dnd_set_drag_payload(DragItem::Entry { list: index, index: row });
            if current == Some(row) {
                label.on_hover_text(format!("On deck {}", deck.letter()));
            } else if next == Some(row) {
                label.on_hover_text("Next");
            }

            let rect = inner.response.rect;
            if next == Some(row) {
                fill_background(ui, background, rect, colour.gamma_multiply(0.18));
            }

            // Dropping onto a row inserts before it.
            let drop = ui.interact(rect, ui.id().with(("playlist-drop", index, row)), Sense::hover());
            if drop.dnd_hover_payload::<DragItem>().is_some() {
                ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(2.0, colour));
            }
            if let Some(item) = drop.dnd_release_payload::<DragItem>() {
                edits.push(Edit::Drop { item: (*item).clone(), before: row });
            }
        }

        if let Some(row) = load {
            let path = self.playlists[index].list.entries()[row].clone();
            requests.push(Request::Load { deck, path, entry: Some(row) });
        }
    }

    fn apply_edits(&mut self, index: usize, edits: Vec<Edit>) {
        for edit in edits {
            match edit {
                Edit::Remove(row) => {
                    self.remember_for_undo(index);
                    self.playlists[index].list.remove(row);
                }
                Edit::Drop { item: DragItem::Track(path), before } => {
                    self.playlists[index].list.insert(before, path);
                }
                Edit::Drop { item: DragItem::Entry { list, index: from }, before } => {
                    if list == index {
                        self.playlists[index].list.move_before(from, before);
                    } else if let Some(path) = self.playlists[list].list.remove(from) {
                        // From the other deck's playlist: it moves over.
                        self.playlists[index].list.insert(before, path);
                        self.save_playlist(list);
                    }
                }
            }
            self.save_playlist(index);
        }
    }

    fn playlist_menu(
        &mut self,
        ui: &mut egui::Ui,
        index: usize,
        view: &View,
        requests: &mut Vec<Request>,
    ) {
        ui.menu_button("File", |ui| {
            let empty = self.playlists[index].list.is_empty();
            if ui.add_enabled(!empty, egui::Button::new("Sort by tempo")).clicked() {
                self.remember_for_undo(index);
                // Slowest first; tracks without a measured tempo go last.
                self.playlists[index].list.sort_by_key(|path| match (view.facts)(path) {
                    TrackFacts::Known { bpm: Some(bpm), .. } => (0, (bpm * 100.0) as u64),
                    _ => (1, 0),
                });
                self.save_playlist(index);
                ui.close();
            }
            if ui.add_enabled(!empty, egui::Button::new("Sort by key")).clicked() {
                self.remember_for_undo(index);
                // Round the wheel: 1A, 1B, 2A, …; unknown keys go last.
                self.playlists[index].list.sort_by_key(|path| {
                    let key = match (view.facts)(path) {
                        TrackFacts::Known { key: Some(code), .. } => MusicalKey::from_camelot(&code),
                        _ => None,
                    };
                    key.map_or((99, false), |k| (k.camelot_number(), !k.minor))
                });
                self.save_playlist(index);
                ui.close();
            }
            ui.separator();
            if ui.button("Open…").on_hover_text("Replace this playlist by one from a file").clicked() {
                requests.push(Request::Ask(Asked::PlaylistToOpen(index)));
                ui.close();
            }
            if ui.button("Save a copy as…").clicked() {
                requests.push(Request::Ask(Asked::PlaylistCopy(index)));
                ui.close();
            }
            if ui.add_enabled(!empty, egui::Button::new("Clear")).clicked() {
                self.remember_for_undo(index);
                self.playlists[index].list.clear();
                self.save_playlist(index);
                ui.close();
            }
            ui.separator();
            let undo = egui::Button::new("Undo");
            if ui
                .add_enabled(self.playlists[index].undo.is_some(), undo)
                .on_hover_text(
                    "Bring the playlist back as it was before it was last cleared, replaced, \
                     sorted or had an entry removed",
                )
                .clicked()
            {
                if let Some(before) = self.playlists[index].undo.take() {
                    self.playlists[index].list = before;
                    self.save_playlist(index);
                }
                ui.close();
            }
        });
    }
}

/// One list row: fixed height, laid out from the right, so that the buttons
/// keep their place and the name takes what is left.
fn row_layout<R>(
    ui: &mut egui::Ui,
    contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    let size = vec2(ui.available_width(), ROW_HEIGHT);
    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), contents)
}

/// The name in a row: fills the remaining width, `indent` in from the
/// left, cut short with an ellipsis if needed, and reacts to clicks and
/// drags.
fn name_label(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>, indent: f32) -> egui::Response {
    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
        ui.add_space(indent);
        let label =
            egui::Label::new(text).truncate().selectable(false).sense(Sense::click_and_drag());
        let response = ui.add(label);
        // Let the whole remaining width react, not just the text.
        let rest = ui.available_rect_before_wrap();
        response.union(ui.interact(rest, response.id.with("rest"), Sense::click_and_drag()))
    })
    .inner
}

/// How wide the columns of figures in a row are: tempo, key and length
/// each have their place whatever is in them, so that they stand under
/// one another down the list.
#[derive(Clone, Copy, Debug)]
struct Columns {
    tempo: f32,
    key: f32,
    time: f32,
}

impl Columns {
    fn of(ui: &egui::Ui) -> Columns {
        let font = TextStyle::Body.resolve(ui.style());
        let width = |widest: &str| {
            ui.painter().layout_no_wrap(widest.to_owned(), font.clone(), Color32::WHITE).size().x.ceil()
        };
        Columns { tempo: width("888.8"), key: width("10B"), time: width("88:88") }
    }
}

/// What stands in the columns of one row, from the right: the text, its
/// colour, and whether it is set in italics. `None` where the row has
/// nothing more to show: a column left empty at the end is not kept free,
/// its room goes to the track's name.
type Figures = [Option<(String, Color32, bool)>; 3];

/// Work out a row's length, key and tempo for their columns, coloured
/// where they go with what is playing.
fn figures_of(
    visuals: &egui::Visuals,
    length: &str,
    facts: TrackFacts,
    reference: Option<&Reference>,
) -> Figures {
    let colour = |fits: bool| if fits { FITS } else { visuals.text_color() };
    let (key, tempo) = match facts {
        TrackFacts::Known { bpm, key } => {
            let key = key.unwrap_or_default();
            let key_fits = reference.is_some_and(|r| r.key_fits(&key));
            let tempo_fits = bpm.is_some_and(|bpm| reference.is_some_and(|r| r.tempo_fits(bpm)));
            let tempo = bpm.map(|bpm| format!("{bpm:.1}")).unwrap_or_default();
            ((key, colour(key_fits), false), (tempo, colour(tempo_fits), false))
        }
        // In the place of both, which `figures` gives it.
        TrackFacts::Analysing => {
            let word = ("analysing…".to_owned(), visuals.weak_text_color(), true);
            (word, Default::default())
        }
        TrackFacts::Unknown => Default::default(),
    };
    let mut all = [Some((length.to_owned(), visuals.weak_text_color(), false)), Some(key), Some(tempo)];
    // From the left, drop what is empty, up to the first that is not.
    for figure in all.iter_mut().rev() {
        if figure.as_ref().is_some_and(|(text, ..)| !text.is_empty()) {
            break;
        }
        *figure = None;
    }
    all
}

/// The figures of a row, each in its column: length, key and tempo. The
/// row is laid out from the right, so the length comes first.
fn figures(
    ui: &mut egui::Ui,
    columns: &Columns,
    length: &str,
    facts: TrackFacts,
    reference: Option<&Reference>,
) {
    let analysing = matches!(facts, TrackFacts::Analysing);
    let [length, key, tempo] = figures_of(ui.visuals(), length, facts, reference);
    if let Some((text, colour, italics)) = length {
        figure(ui, columns.time, &text, colour, italics);
    }
    if analysing {
        // One word in the place of key and tempo.
        if let Some((text, colour, italics)) = key {
            let both = columns.key + ui.spacing().item_spacing.x + columns.tempo;
            figure(ui, both, &text, colour, italics);
        }
        return;
    }
    for (width, cell) in [(columns.key, key), (columns.tempo, tempo)] {
        if let Some((text, colour, italics)) = cell {
            figure(ui, width, &text, colour, italics);
        }
    }
}

/// One figure of a row, in a column of the given width, set against the
/// column's right-hand edge. Empty text leaves the column empty.
fn figure(ui: &mut egui::Ui, width: f32, text: &str, colour: Color32, italics: bool) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, ROW_HEIGHT), Sense::hover());
    if text.is_empty() {
        return;
    }
    let font = TextStyle::Body.resolve(ui.style());
    let format = TextFormat { italics, ..TextFormat::simple(font, colour) };
    let galley = ui.painter().layout_job(LayoutJob::single_section(text.to_owned(), format));
    let place = pos2(rect.right() - galley.size().x, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(place, galley, colour);
}

/// The mark that says whether something is folded away: a small triangle,
/// pointing down at what is listed, or to the right at what is not.
fn paint_fold_mark(painter: &egui::Painter, centre: Pos2, open: bool, colour: Color32) {
    let (long, short) = (4.5, 3.0);
    let points = if open {
        vec![centre + vec2(-long, -short), centre + vec2(long, -short), centre + vec2(0.0, short)]
    } else {
        vec![centre + vec2(-short, -long), centre + vec2(short, 0.0), centre + vec2(-short, long)]
    };
    painter.add(egui::Shape::convex_polygon(points, colour, Stroke::NONE));
}

/// An order's name in the menu, and what it is in a sentence.
fn name_and_hint(order: Order) -> (&'static str, &'static str) {
    match order {
        Order::Artist => (
            "Artist",
            "Artist, album, track, as the folders have them: a heading for every folder in \
             the music folder, under it one for every folder below, the tracks in the order \
             of their files",
        ),
        Order::Album => ("Album", "A heading for every album, the tracks in the order of their files"),
        Order::Newest => (
            "Newest",
            "The files that changed last first, a heading for every month. (The date of a \
             file is all that is known about when a track came into the library.)",
        ),
        Order::Tempo => (
            "Tempo",
            "The slowest first, a heading for every ten beats per minute; tracks that have \
             not been analysed come last",
        ),
        Order::Key => (
            "Key",
            "Round the wheel: 1A, 1B, 2A and so on, within a key the slowest first; tracks \
             that have not been analysed come last",
        ),
    }
}

/// What an order's headings are, several of them: "1,023 artists".
fn headings_of(order: Order) -> &'static str {
    match order {
        Order::Artist => "artists",
        Order::Album => "albums",
        Order::Newest => "months",
        Order::Tempo => "tempos",
        Order::Key => "keys",
    }
}

/// The heading of the tracks that have nothing to be filed under.
fn nameless(order: Order) -> &'static str {
    match order {
        Order::Artist => "In the music folder itself",
        Order::Album => "No album tag",
        Order::Newest => "Date not known",
        Order::Tempo => "Tempo not measured",
        Order::Key => "Key not measured",
    }
}

/// A count with its thousands set apart: 23,475.
fn grouped(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (place, digit) in digits.chars().enumerate() {
        if place > 0 && (digits.len() - place).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// How many tracks the search found, and of how many: "312 of 23,475",
/// or just "23,475" when nothing is left out.
fn found_of(found: usize, all: usize) -> String {
    if found == all { grouped(all) } else { format!("{} of {}", grouped(found), grouped(all)) }
}

/// Reserve a place in the paint order for a row's background, to be filled
/// in once the row's size is known.
fn reserve_background(ui: &egui::Ui) -> egui::layers::ShapeIdx {
    ui.painter().add(egui::Shape::Noop)
}

fn fill_background(ui: &egui::Ui, slot: egui::layers::ShapeIdx, rect: Rect, colour: Color32) {
    let rect = Rect::from_min_max(pos2(rect.left() - 2.0, rect.top()), rect.max);
    ui.painter().set(slot, egui::Shape::rect_filled(rect, 3.0, colour));
}

/// Seconds as `m:ss`; empty when the length is unknown.
fn short_clock(seconds: f32) -> String {
    if seconds <= 0.0 {
        return String::new();
    }
    let whole = seconds.round() as u64;
    format!("{}:{:02}", whole / 60, whole % 60)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// The generated music folder of the library crate's tests.
    fn music() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../djane-library/tests/fixtures/music")
    }

    fn track(name: &str) -> PathBuf {
        music().join(name)
    }

    /// A browser with its files in a fresh folder, its first scan finished.
    fn browser(data: &str) -> (Browser, egui::Context, Paths) {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/tests").join(data);
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths::all_in(&dir);
        let ctx = egui::Context::default();
        let mut browser = Browser::new(paths.clone(), Some(music()), &ctx);
        finish_scan(&mut browser);
        (browser, ctx, paths)
    }

    fn finish_scan(browser: &mut Browser) {
        let started = Instant::now();
        while browser.is_scanning() {
            assert!(started.elapsed() < Duration::from_secs(20), "the scan did not finish");
            std::thread::sleep(Duration::from_millis(5));
            browser.poll();
        }
    }

    fn names(browser: &Browser, list: usize) -> Vec<String> {
        browser.playlists[list].list.entries().iter().map(|p| browser.name_of(p)).collect()
    }

    /// Draw one frame of the browser with the given input events.
    fn frame(
        ctx: &egui::Context,
        browser: &mut Browser,
        modifiers: Modifiers,
        events: Vec<egui::Event>,
    ) -> Vec<Request> {
        frame_of_height(ctx, browser, 420.0, modifiers, events)
    }

    /// The same in a window of a height of one's choosing: a low one has
    /// room for a few rows only, so that even a small list scrolls.
    fn frame_of_height(
        ctx: &egui::Context,
        browser: &mut Browser,
        height: f32,
        modifiers: Modifiers,
        events: Vec<egui::Event>,
    ) -> Vec<Request> {
        let view = quiet_view();
        let mut requests = Vec::new();
        let _ = ctx.run_ui(screen(height, modifiers, events), |ui| {
            egui::CentralPanel::default().show(ui, |ui| requests.extend(browser.ui(ui, &view)));
        });
        requests
    }

    /// What a window of the given height hands the browser for one frame.
    fn screen(height: f32, modifiers: Modifiers, events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1180.0, height))),
            focused: true,
            modifiers,
            events,
            ..Default::default()
        }
    }

    /// Nothing playing, nothing previewed, nothing known about any track.
    fn quiet_view() -> View<'static> {
        View {
            audition: None,
            audition_loading: None,
            cue_available: true,
            deck_playing: [false; 2],
            deck_colours: [Color32::LIGHT_BLUE, Color32::GOLD],
            facts: &|_| TrackFacts::Unknown,
            reference: None,
        }
    }

    /// Draw one frame with what the rest of the app would tell the browser.
    fn draw(ctx: &egui::Context, browser: &mut Browser, height: f32, view: &View) {
        let _ = ctx.run_ui(screen(height, Modifiers::NONE, vec![]), |ui| {
            egui::CentralPanel::default().show(ui, |ui| browser.ui(ui, view));
        });
    }

    /// A track that is not on any disk, for a library made up in a test.
    fn song(artist: &str, title: &str, album: &str) -> TrackMeta {
        TrackMeta {
            path: PathBuf::from(format!("/music/{artist}/{album}/{title}.mp3")),
            artist: artist.into(),
            title: title.into(),
            album: album.into(),
            ..Default::default()
        }
    }

    /// Five made-up tracks by three artists.
    fn made_up_library() -> Library {
        Library::new(
            "/music".into(),
            vec![
                song("ABBA", "Waterloo", "Waterloo"),
                song("ABBA", "Money, Money, Money", "Arrival"),
                song("ABBA", "Dancing Queen", "Arrival"),
                song("Björk", "Army of Me", "Post"),
                song("Blondie", "Call Me", "Greatest"),
            ],
        )
    }

    /// Which of the strip's marks has this name.
    fn mark(browser: &Browser, name: &str) -> usize {
        browser.marks.iter().position(|mark| mark == name).unwrap()
    }

    /// The name of the track the keyboard is on, if it is on a track.
    fn selected_name(browser: &Browser) -> Option<String> {
        browser.selected_path().map(|path| browser.name_of(&path))
    }

    /// The list as it stands, a line per row: headings with the number of
    /// their tracks, albums' headings in square brackets and set in under
    /// their artist's, and tracks set in under their heading.
    fn listed(browser: &Browser) -> Vec<String> {
        let title = |index: usize| browser.library.get(index).unwrap().title_or_file_name();
        let mut under_album = false;
        let mut lines = Vec::new();
        for row in &browser.rows {
            lines.push(match *row {
                Row::Heading(group) => {
                    under_album = false;
                    let group = &browser.groups[group];
                    format!("{} ({})", group.name, group.results.len())
                }
                Row::Part(group, part) => {
                    under_album = true;
                    let album = &browser.groups[group].parts[part];
                    format!("  [{}] ({})", album.name, album.results.len())
                }
                Row::Track(index) if under_album => format!("    {}", title(index)),
                Row::Track(index) => format!("  {}", title(index)),
                Row::Only(index) => {
                    under_album = false;
                    browser.library.get(index).unwrap().display_name()
                }
            });
        }
        lines
    }

    fn key(key: Key, modifiers: Modifiers) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    #[test]
    fn a_playlist_that_was_cleared_replaced_or_cut_can_be_brought_back() {
        let (mut b, ctx, paths) = browser("undo");
        b.add_to_playlist(0, track("new-order-blue-monday.mp3"));
        b.add_to_playlist(0, track("Sub Folder/track02.mp3"));
        let both = names(&b, 0);

        // An entry removed with its × button.
        b.apply_edits(0, vec![Edit::Remove(0)]);
        assert_eq!(names(&b, 0).len(), 1);
        b.playlists[0].list = b.playlists[0].undo.take().unwrap();
        assert_eq!(names(&b, 0), both);

        // Another playlist opened in its place, from a file that is not
        // UTF-8 at that: what was there is kept for Undo.
        let other = paths.playlist("a").with_file_name("other.m3u");
        std::fs::write(&other, format!("{}\n", track("Sub Folder/untagged file.MP3").display())).unwrap();
        b.answer(Asked::PlaylistToOpen(0), other.clone(), &ctx);
        assert_eq!(names(&b, 0), ["untagged file"]);
        assert_eq!(playlist::read(&paths.playlist("a")).unwrap().len(), 1, "saved as the deck's playlist");
        let before = b.playlists[0].undo.clone().unwrap();
        assert_eq!(before.entries().len(), 2);

        // A copy saved elsewhere leaves the playlist as it is.
        let copy = paths.playlist("a").with_file_name("copy.m3u8");
        b.answer(Asked::PlaylistCopy(0), copy.clone(), &ctx);
        assert_eq!(playlist::read(&copy).unwrap(), b.playlists[0].list.entries());
        // A file that cannot be read is reported, and changes nothing.
        b.answer(Asked::PlaylistToOpen(0), paths.playlist("a").with_file_name("none.m3u"), &ctx);
        assert!(b.playlists[0].error.is_some());
        assert_eq!(names(&b, 0), ["untagged file"]);
    }

    #[test]
    fn files_that_cannot_be_read_are_set_aside_not_written_over() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/tests/set-aside");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let paths = Paths::all_in(&dir);
        std::fs::write(paths.settings_file(), "music_folder = [oops").unwrap();
        std::fs::write(paths.playlist("a"), [0xff, 0xfe, b'\n']).unwrap();
        // A folder where a playlist file should be: it cannot be read.
        std::fs::create_dir_all(paths.playlist("b")).unwrap();

        let ctx = egui::Context::default();
        let mut b = Browser::new(paths.clone(), Some(music()), &ctx);
        finish_scan(&mut b);
        assert!(b.notice.as_ref().is_some_and(|n| n.contains("not valid")), "{:?}", b.notice);
        assert!(b.playlists[1].error.is_some());
        // Nothing has been touched so far.
        assert_eq!(std::fs::read_to_string(paths.settings_file()).unwrap(), "music_folder = [oops");

        // The first change of a setting: the old file is kept next to it.
        assert!(b.update_settings(|s| s.buffer_frames = 512));
        let aside = paths.settings_file().with_file_name("settings.toml.bad");
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), "music_folder = [oops");
        assert_eq!(Settings::load(&paths.settings_file()).unwrap().buffer_frames, 512);
        assert!(b.notice.as_ref().is_some_and(|n| n.contains("settings.toml.bad")), "{:?}", b.notice);
        // Later changes do not set anything aside again.
        std::fs::remove_file(&aside).unwrap();
        assert!(b.update_settings(|s| s.buffer_frames = 128));
        assert!(!aside.exists());
    }

    #[test]
    fn a_music_folder_that_has_gone_keeps_the_library_from_last_time() {
        let (mut b, ctx, paths) = browser("folder-gone");
        assert_eq!(b.library.len(), 3);
        let index = std::fs::read_to_string(paths.library_index()).unwrap();

        // The next start finds the folder gone (its disk is not plugged
        // in): pretend by pointing the index and the browser at a folder
        // that is not there.
        let gone = PathBuf::from("/no/such/music/folder");
        let moved = index.replace(&music().display().to_string(), &gone.display().to_string());
        std::fs::write(paths.library_index(), &moved).unwrap();
        let mut again = Browser::new(paths.clone(), Some(gone), &ctx);
        assert_eq!(again.library.len(), 3, "shown from the index straight away");
        finish_scan(&mut again);
        assert_eq!(again.library.len(), 3, "and still there after the scan that found nothing to read");
        assert!(again.notice.as_ref().is_some_and(|n| n.contains("Cannot read the music folder")));
        assert_eq!(std::fs::read_to_string(paths.library_index()).unwrap(), moved, "the index is as it was");
        // (`b` is only here to have made the index.)
        b.poll();
    }

    #[test]
    fn playlist_edits_are_saved_and_survive_a_restart() {
        let (mut b, ctx, paths) = browser("edits");
        assert_eq!(b.library.len(), 3);

        b.add_to_playlist(0, track("new-order-blue-monday.mp3"));
        b.add_to_playlist(0, track("Sub Folder/track02.mp3"));
        assert_eq!(names(&b, 0), ["New Order – Blue Monday", "Beyoncé – Déjà Vu"]);

        // A library track dropped onto the first row goes in front of it.
        let dropped = DragItem::Track(track("Sub Folder/untagged file.MP3"));
        b.apply_edits(0, vec![Edit::Drop { item: dropped, before: 0 }]);
        assert_eq!(names(&b, 0), ["untagged file", "New Order – Blue Monday", "Beyoncé – Déjà Vu"]);

        // The last entry dragged to the top.
        let moved = DragItem::Entry { list: 0, index: 2 };
        b.apply_edits(0, vec![Edit::Drop { item: moved, before: 0 }]);
        assert_eq!(names(&b, 0), ["Beyoncé – Déjà Vu", "untagged file", "New Order – Blue Monday"]);

        // An entry dragged to the other deck's playlist moves over.
        let across = DragItem::Entry { list: 0, index: 0 };
        b.apply_edits(1, vec![Edit::Drop { item: across, before: 0 }]);
        assert_eq!(names(&b, 0), ["untagged file", "New Order – Blue Monday"]);
        assert_eq!(names(&b, 1), ["Beyoncé – Déjà Vu"]);

        // Both files on disk match, with names and lengths for other players.
        assert_eq!(playlist::read(&paths.playlist("a")).unwrap(), b.playlists[0].list.entries());
        assert_eq!(playlist::read(&paths.playlist("b")).unwrap(), b.playlists[1].list.entries());
        let text = std::fs::read_to_string(paths.playlist("b")).unwrap();
        assert!(text.contains("#EXTINF:3,Beyoncé – Déjà Vu"), "{text}");

        // A new start finds the playlists again, and shows the library from
        // its index before the new scan has finished.
        let mut again = Browser::new(paths.clone(), Some(music()), &ctx);
        assert_eq!(again.library.len(), 3);
        assert_eq!(names(&again, 0), ["untagged file", "New Order – Blue Monday"]);
        assert_eq!(names(&again, 1), ["Beyoncé – Déjà Vu"]);
        finish_scan(&mut again);

        again.apply_edits(0, vec![Edit::Remove(0)]);
        assert_eq!(playlist::read(&paths.playlist("a")).unwrap().len(), 1);
    }

    #[test]
    fn advancing_walks_through_the_playlist() {
        let (mut b, _ctx, _paths) = browser("advance");
        b.add_to_playlist(1, track("new-order-blue-monday.mp3"));
        b.add_to_playlist(1, track("Sub Folder/track02.mp3"));

        assert_eq!(b.advance(DeckId::B), Some(track("new-order-blue-monday.mp3")));
        assert_eq!(b.playlists[1].list.current(), Some(0));
        assert_eq!(b.advance(DeckId::B), Some(track("Sub Folder/track02.mp3")));
        assert_eq!(b.advance(DeckId::B), None);
        assert_eq!(b.advance(DeckId::A), None, "deck A's playlist is empty");

        // An entry of deck B's playlist dragged onto deck B becomes current;
        // dragged onto deck A it does not touch either marker.
        let entry = DragItem::Entry { list: 1, index: 0 };
        assert_eq!(b.path_of(&entry), Some(track("new-order-blue-monday.mp3")));
        b.mark_loaded(DeckId::A, &entry);
        assert_eq!(b.playlists[1].list.current(), Some(1));
        b.mark_loaded(DeckId::B, &entry);
        assert_eq!(b.playlists[1].list.current(), Some(0));
    }

    #[test]
    fn search_and_add_from_the_keyboard() {
        let (mut b, ctx, paths) = browser("keyboard");
        frame(&ctx, &mut b, Modifiers::NONE, vec![]);

        // ⌘F puts the cursor in the search field; typing narrows the list.
        frame(&ctx, &mut b, Modifiers::COMMAND, vec![key(Key::F, Modifiers::COMMAND)]);
        frame(&ctx, &mut b, Modifiers::NONE, vec![egui::Event::Text("DEJA beyonce".into())]);
        assert_eq!(b.query, "DEJA beyonce");
        assert_eq!(b.results.len(), 1);

        // Enter adds the selected track to playlist A, Shift+Enter to B.
        frame(&ctx, &mut b, Modifiers::NONE, vec![key(Key::Enter, Modifiers::NONE)]);
        assert_eq!(names(&b, 0), ["Beyoncé – Déjà Vu"]);
        frame(&ctx, &mut b, Modifiers::SHIFT, vec![key(Key::Enter, Modifiers::SHIFT)]);
        assert_eq!(names(&b, 1), ["Beyoncé – Déjà Vu"]);
        assert_eq!(names(&b, 0).len(), 1);
        assert_eq!(playlist::read(&paths.playlist("b")).unwrap().len(), 1);
    }

    #[test]
    fn text_typed_outside_any_field_becomes_a_search() {
        let (mut b, ctx, _paths) = browser("type-ahead");
        frame(&ctx, &mut b, Modifiers::NONE, vec![]);
        assert_eq!(b.results.len(), 3);

        // The app hands over what was typed with the cursor in no field.
        b.type_ahead("bl");
        frame(&ctx, &mut b, Modifiers::NONE, vec![]);
        assert_eq!(b.query, "bl");
        assert_eq!(b.results.len(), 1, "the list is narrowed at once");

        // The cursor is now in the field, after what was typed: the rest
        // of the word goes straight in, at the end.
        frame(&ctx, &mut b, Modifiers::NONE, vec![egui::Event::Text("ue mon".into())]);
        assert_eq!(b.query, "blue mon");
        assert_eq!(b.results.len(), 1);
        frame(&ctx, &mut b, Modifiers::NONE, vec![key(Key::Enter, Modifiers::NONE)]);
        assert_eq!(names(&b, 0), ["New Order – Blue Monday"]);
    }

    #[test]
    fn arrow_keys_move_through_the_results() {
        let (mut b, ctx, _paths) = browser("arrows");
        frame(&ctx, &mut b, Modifiers::NONE, vec![]);
        frame(&ctx, &mut b, Modifiers::COMMAND, vec![key(Key::F, Modifiers::COMMAND)]);
        // The frame in which the ⌘ and F keys come back up. (The field keeps
        // the arrow keys to itself only from its second focused frame on.)
        frame(&ctx, &mut b, Modifiers::NONE, vec![]);
        // With all tracks listed, the keyboard starts on the first track,
        // not on its heading. (The test library has a file in the music
        // folder itself and two in a folder; no folder is in a folder.)
        b.set_folded(false);
        assert_eq!(listed(&b), [" (1)", "  Blue Monday", "Sub Folder (2)", "  Déjà Vu", "  untagged file"]);
        assert_eq!(selected_name(&b).as_deref(), Some("New Order – Blue Monday"));

        // The arrows go from track to track, past the headings.
        frame(&ctx, &mut b, Modifiers::NONE, vec![key(Key::ArrowDown, Modifiers::NONE)]);
        assert_eq!(selected_name(&b).as_deref(), Some("Beyoncé – Déjà Vu"));
        frame(&ctx, &mut b, Modifiers::NONE, vec![key(Key::ArrowDown, Modifiers::NONE)]);
        frame(&ctx, &mut b, Modifiers::NONE, vec![key(Key::ArrowDown, Modifiers::NONE)]);
        assert_eq!(selected_name(&b).as_deref(), Some("untagged file"), "stops at the last row");
        frame(&ctx, &mut b, Modifiers::NONE, vec![key(Key::ArrowUp, Modifiers::NONE)]);
        assert_eq!(selected_name(&b).as_deref(), Some("Beyoncé – Déjà Vu"));

        frame(&ctx, &mut b, Modifiers::NONE, vec![key(Key::Enter, Modifiers::NONE)]);
        assert_eq!(names(&b, 0), ["Beyoncé – Déjà Vu"]);

        // Home and End go to the ends of the list, Page Up and Down by
        // what is in view (here: all of it).
        frame(&ctx, &mut b, Modifiers::NONE, vec![key(Key::Home, Modifiers::NONE)]);
        assert_eq!(selected_name(&b).as_deref(), Some("New Order – Blue Monday"));
        frame(&ctx, &mut b, Modifiers::NONE, vec![key(Key::End, Modifiers::NONE)]);
        assert_eq!(selected_name(&b).as_deref(), Some("untagged file"));
        frame(&ctx, &mut b, Modifiers::NONE, vec![key(Key::PageUp, Modifiers::NONE)]);
        assert_eq!(selected_name(&b).as_deref(), Some("New Order – Blue Monday"));
        frame(&ctx, &mut b, Modifiers::NONE, vec![key(Key::PageDown, Modifiers::NONE)]);
        assert_eq!(selected_name(&b).as_deref(), Some("untagged file"));
        // With a search typed, Home and End are for moving in its text.
        frame(&ctx, &mut b, Modifiers::NONE, vec![egui::Event::Text("e".into())]);
        assert_eq!(b.results.len(), 3, "every track has an e in its name or its folder's");
        assert_eq!(selected_name(&b).as_deref(), Some("New Order – Blue Monday"));
        frame(&ctx, &mut b, Modifiers::NONE, vec![key(Key::End, Modifiers::NONE)]);
        assert_eq!(selected_name(&b).as_deref(), Some("New Order – Blue Monday"));
    }

    #[test]
    fn the_library_is_listed_by_artist_and_album_as_the_folders_have_them() {
        let (mut b, ctx, _paths) = browser("artists");
        b.set_library(made_up_library());
        frame(&ctx, &mut b, Modifiers::NONE, vec![]);
        // The list starts folded: the artists, and nothing to scroll
        // through but them.
        let folded = ["ABBA (3)", "Björk (1)", "Blondie (1)"];
        assert_eq!(listed(&b), folded);
        assert_eq!((b.selected, selected_name(&b)), (0, None), "the keyboard is on a heading");

        // A click on an artist lists the albums, folded; the keyboard is
        // on the first of them.
        b.turn(Fold::Group(0));
        let albums = ["ABBA (3)", "  [Arrival] (2)", "  [Waterloo] (1)", "Björk (1)", "Blondie (1)"];
        assert_eq!(listed(&b), albums);
        assert_eq!(b.rows.get(b.selected), Some(&Row::Part(0, 0)));
        // A click on an album lists its tracks, in the order of the files.
        b.turn(Fold::Part(0, 0));
        assert_eq!(
            listed(&b),
            [
                "ABBA (3)",
                "  [Arrival] (2)",
                "    Dancing Queen",
                "    Money, Money, Money",
                "  [Waterloo] (1)",
                "Björk (1)",
                "Blondie (1)"
            ]
        );
        assert_eq!(selected_name(&b).as_deref(), Some("ABBA – Dancing Queen"));
        // Another album: the one that was open folds. One at a time.
        b.turn(Fold::Part(0, 1));
        assert_eq!(
            listed(&b),
            ["ABBA (3)", "  [Arrival] (2)", "  [Waterloo] (1)", "    Waterloo", "Björk (1)", "Blondie (1)"]
        );
        // A click on the open album folds it; the artist stays open.
        b.turn(Fold::Part(0, 1));
        assert_eq!(listed(&b), albums);
        assert_eq!(b.rows.get(b.selected), Some(&Row::Part(0, 1)));

        // Another artist: the one that was open folds, albums and all. An
        // artist with one album and nothing else is opened album and all.
        b.turn(Fold::Part(0, 0));
        b.turn(Fold::Group(1));
        assert_eq!(listed(&b), ["ABBA (3)", "Björk (1)", "  [Post] (1)", "    Army of Me", "Blondie (1)"]);
        assert_eq!(selected_name(&b).as_deref(), Some("Björk – Army of Me"));
        // A click on the open artist folds it again.
        b.turn(Fold::Group(1));
        assert_eq!(listed(&b), folded);
        assert_eq!((b.selected, selected_name(&b)), (1, None));

        // From the keyboard: Enter on a heading opens it, an artist's as
        // an album's; on a track it adds the track to playlist A. (After
        // Enter the field has the cursor again a frame later, as after ⌘F:
        // the frame in which the key comes back up.)
        let press = |b: &mut Browser, pressed: Key| {
            frame(&ctx, b, Modifiers::NONE, vec![key(pressed, Modifiers::NONE)]);
            frame(&ctx, b, Modifiers::NONE, vec![]);
        };
        frame(&ctx, &mut b, Modifiers::COMMAND, vec![key(Key::F, Modifiers::COMMAND)]);
        frame(&ctx, &mut b, Modifiers::NONE, vec![]);
        press(&mut b, Key::ArrowUp);
        press(&mut b, Key::Enter);
        assert_eq!(listed(&b), albums);
        press(&mut b, Key::ArrowDown);
        assert_eq!(b.rows.get(b.selected), Some(&Row::Part(0, 1)));
        press(&mut b, Key::Enter);
        assert_eq!(selected_name(&b).as_deref(), Some("ABBA – Waterloo"));
        assert!(names(&b, 0).is_empty(), "Enter on a heading adds nothing to a playlist");
        press(&mut b, Key::Enter);
        assert_eq!(names(&b, 0), ["ABBA – Waterloo"]);
        // The arrows go on from the tracks to the headings that are folded.
        frame(&ctx, &mut b, Modifiers::NONE, vec![key(Key::ArrowDown, Modifiers::NONE)]);
        assert_eq!(b.rows.get(b.selected), Some(&Row::Heading(1)));
        frame(&ctx, &mut b, Modifiers::NONE, vec![key(Key::ArrowUp, Modifiers::NONE)]);
        frame(&ctx, &mut b, Modifiers::NONE, vec![key(Key::ArrowUp, Modifiers::NONE)]);
        assert_eq!(b.rows.get(b.selected), Some(&Row::Part(0, 0)));

        // Everything listed, by the mark in front of "Library": three
        // artists, four albums, five tracks. A click on a heading folds
        // that one away, and leaves the others.
        b.set_folded(false);
        assert_eq!(listed(&b).len(), 12);
        b.turn(Fold::Part(0, 0));
        assert_eq!(listed(&b).len(), 10);
        b.turn(Fold::Group(2));
        assert_eq!(listed(&b).len(), 8);
        b.turn(Fold::Part(0, 0));
        assert_eq!(listed(&b).len(), 10);
        // And folded again, all of them.
        b.set_folded(true);
        assert_eq!(listed(&b), folded);
        b.turn(Fold::Group(0));
        b.turn(Fold::Part(0, 1));

        // What a search finds is listed in full, whatever is folded away,
        // and nothing of it folds. An artist of whom it finds one track
        // has it in one line, without a heading of its own.
        frame(&ctx, &mut b, Modifiers::NONE, vec![egui::Event::Text("army".into())]);
        assert_eq!(listed(&b), ["Björk – Army of Me"]);
        assert_eq!(selected_name(&b).as_deref(), Some("Björk – Army of Me"));
        b.turn(Fold::Group(0));
        assert_eq!(listed(&b), ["Björk – Army of Me"]);
        frame(&ctx, &mut b, Modifiers::SHIFT, vec![key(Key::Enter, Modifiers::SHIFT)]);
        assert_eq!(names(&b, 1), ["Björk – Army of Me"]);
        // With the search cleared, the list is folded as it was.
        b.query.clear();
        b.run_search(&|_| TrackFacts::Unknown);
        assert_eq!(
            listed(&b),
            ["ABBA (3)", "  [Arrival] (2)", "  [Waterloo] (1)", "    Waterloo", "Björk (1)", "Blondie (1)"]
        );
        // It all draws, the album's heading kept at the top included.
        b.set_folded(false);
        b.jump_to(2);
        frame_of_height(&ctx, &mut b, 120.0, Modifiers::NONE, vec![]);
        assert_eq!(b.part_of(b.top_row), Some((0, 0)));
    }

    #[test]
    fn an_opened_heading_shows_what_is_under_it_with_as_little_movement_as_can_be() {
        let (mut b, ctx, _paths) = browser("open-in-view");
        b.set_library(made_up_library());
        frame(&ctx, &mut b, Modifiers::NONE, vec![]);
        assert_eq!(listed(&b), ["ABBA (3)", "Björk (1)", "Blondie (1)"]);

        // A window with room for three rows, the list at its top.
        (b.top_row, b.rows_in_view, b.scroll_to_row) = (0, 3, None);
        // ABBA: its heading and its two albums' fit where they are.
        b.turn(Fold::Group(0));
        assert_eq!(b.scroll_to_row, None);
        // Its second album, on the last row in view: the track under it is
        // just out of view, and the list moves up one row.
        b.turn(Fold::Part(0, 1));
        assert_eq!(b.scroll_to_row.take(), Some(1));
        b.top_row = 1;
        // The first album has two tracks. It folds the second, below it,
        // which moves nothing; its own tracks fit under it.
        b.turn(Fold::Part(0, 0));
        assert_eq!(b.scroll_to_row, None);

        // Blondie, below. ABBA folds, three rows above it: the heading
        // stays on its row of the window, and the list moves no further
        // than it takes to show the album and the track under it.
        assert_eq!(listed(&b).len(), 7);
        (b.top_row, b.rows_in_view) = (4, 3);
        assert_eq!(b.row_of_fold(Fold::Group(2)), Some(6));
        b.turn(Fold::Group(2));
        assert_eq!(listed(&b), ["ABBA (3)", "Björk (1)", "Blondie (1)", "  [Greatest] (1)", "    Call Me"]);
        assert_eq!(b.scroll_to_row.take(), Some(2));
        // Folding it again moves nothing.
        b.top_row = 2;
        b.turn(Fold::Group(2));
        assert_eq!(b.scroll_to_row, None);
        assert_eq!(b.rows.get(b.selected), Some(&Row::Heading(2)));

        // More under a heading than fits: it goes to the top, no further.
        b.set_folded(false);
        b.turn(Fold::Group(0));
        (b.top_row, b.rows_in_view, b.scroll_to_row) = (0, 3, None);
        b.turn(Fold::Group(1));
        b.turn(Fold::Group(0));
        assert_eq!(b.scroll_to_row, None, "already at the top");
    }

    #[test]
    fn a_search_gives_a_heading_to_artists_with_several_tracks_only() {
        let (mut b, ctx, _paths) = browser("search-rows");
        b.set_library(made_up_library());
        let found = |b: &mut Browser, query: &str| {
            b.query = query.into();
            b.run_search(&|_| TrackFacts::Unknown);
            listed(b)
        };
        // Two of ABBA's under their heading, with the number found; one
        // each of the others in a line of its own.
        assert_eq!(
            found(&mut b, "o"),
            ["ABBA (2)", "  Money, Money, Money", "  Waterloo", "Björk – Army of Me", "Blondie – Call Me"]
        );
        assert_eq!(selected_name(&b).as_deref(), Some("ABBA – Money, Money, Money"));
        b.move_selection(2);
        assert_eq!(selected_name(&b).as_deref(), Some("Björk – Army of Me"));
        // The strip of letters goes by these rows as well.
        assert_eq!(b.row_of_mark(mark(&b, "B")), Some(3), "B is at Björk's line");
        // It all draws, in a window where it scrolls too.
        frame(&ctx, &mut b, Modifiers::NONE, vec![]);
        b.jump_to(3);
        frame_of_height(&ctx, &mut b, 120.0, Modifiers::NONE, vec![]);
        assert_eq!(selected_name(&b).as_deref(), Some("Björk – Army of Me"));
        // By album: all of them in one go.
        assert_eq!(found(&mut b, "arrival"), ["ABBA (2)", "  Dancing Queen", "  Money, Money, Money"]);
        assert_eq!(found(&mut b, "call"), ["Blondie – Call Me"]);
        // Without a search: the artists, folded; unfolded, each with its
        // heading.
        assert_eq!(found(&mut b, ""), ["ABBA (3)", "Björk (1)", "Blondie (1)"]);
        b.set_folded(false);
        assert_eq!(listed(&b).len(), 12, "three artists, four albums, five tracks");
    }

    #[test]
    fn the_strip_of_letters_goes_to_the_first_artist_under_a_letter() {
        let (mut b, ctx, _paths) = browser("letters");
        frame(&ctx, &mut b, Modifiers::NONE, vec![]);
        let row_of = |b: &Browser, letter: &str| b.row_of_mark(mark(b, letter));
        // The file in the music folder itself is under #, the folder under
        // the letter of its name.
        assert_eq!((row_of(&b, "#"), row_of(&b, "S")), (Some(0), Some(1)));

        b.set_library(made_up_library());
        frame(&ctx, &mut b, Modifiers::NONE, vec![]);
        // In the folded list the marks go to the artists' headings.
        assert_eq!((row_of(&b, "A"), row_of(&b, "B")), (Some(0), Some(1)));
        // With everything listed: ABBA at the top, Björk after ABBA's two
        // albums and three tracks.
        b.set_folded(false);
        assert_eq!((row_of(&b, "A"), row_of(&b, "B")), (Some(0), Some(6)));
        // A letter without artists stands for the next that has some, and
        // after the last of them for that one.
        assert_eq!(row_of(&b, "#"), Some(0));
        assert_eq!(row_of(&b, "C"), Some(6));
        assert_eq!(row_of(&b, "Z"), Some(6));

        // In a window with room for a row or two the list scrolls: going
        // to B brings Björk's heading to the top, and the keyboard to her
        // first track.
        let low = 120.0;
        frame_of_height(&ctx, &mut b, low, Modifiers::NONE, vec![]);
        assert_eq!(b.top_row, 0);
        assert!(b.rows_in_view < 4, "{} rows in view", b.rows_in_view);
        b.jump_to(row_of(&b, "B").unwrap());
        frame_of_height(&ctx, &mut b, low, Modifiers::NONE, vec![]);
        assert_eq!(b.top_row, 6);
        assert_eq!(selected_name(&b).as_deref(), Some("Björk – Army of Me"));
        // Two rows further, the artist's and the album's headings have
        // gone by: the list is still at Björk, in her album.
        b.scroll_to_row = Some(8);
        frame_of_height(&ctx, &mut b, low, Modifiers::NONE, vec![]);
        assert_eq!(b.top_row, 8);
        assert_eq!(b.group_of(b.top_row).map(|g| b.groups[g].name.as_str()), Some("Björk"));
        assert_eq!(b.part_of(b.top_row), Some((1, 0)));
        // The heading kept at the top names the album only when a track
        // of it is the first row below, not for a row that is a heading.
        assert_eq!((b.album_above(8), b.album_above(7), b.album_above(9)), ("Post", "", ""));

        // Folding the list keeps it at the artist it is at.
        b.set_folded(true);
        assert_eq!(b.scroll_to_row, Some(1));
        frame_of_height(&ctx, &mut b, low, Modifiers::NONE, vec![]);
        assert_eq!(b.rows.get(b.selected), Some(&Row::Heading(1)));

        // Nothing found: nowhere to go, and nothing breaks.
        b.query = "no such track".into();
        b.run_search(&|_| TrackFacts::Unknown);
        assert_eq!(row_of(&b, "B"), None);
        b.move_selection(1);
        frame_of_height(&ctx, &mut b, low, Modifiers::NONE, vec![]);
        assert_eq!(selected_name(&b), None);
    }

    #[test]
    fn figures_keep_their_columns_and_empty_ones_at_the_end_give_way() {
        let visuals = egui::Visuals::dark();
        let playing = Reference { bpm: 126.0, key: MusicalKey::from_camelot("8A"), range_percent: 8.0 };
        let texts = |length: &str, facts: TrackFacts| -> Vec<Option<String>> {
            let all = figures_of(&visuals, length, facts, Some(&playing));
            all.into_iter().map(|figure| figure.map(|(text, ..)| text)).collect()
        };
        let known = |bpm: Option<f64>, key: Option<&str>| TrackFacts::Known { bpm, key: key.map(String::from) };
        let some = |text: &str| Some(text.to_owned());

        // From the right: length, key, tempo.
        assert_eq!(texts("4:12", known(Some(125.96), Some("8A"))), [some("4:12"), some("8A"), some("126.0")]);
        // Nothing known: the room of key and tempo goes to the name, and
        // that of the length too where there is none.
        assert_eq!(texts("4:12", TrackFacts::Unknown), [some("4:12"), None, None]);
        assert_eq!(texts("", TrackFacts::Unknown), [None, None, None]);
        assert_eq!(texts("4:12", known(None, None)), [some("4:12"), None, None]);
        // A column that is empty with something to its left is kept, so
        // that what is there stays in its place.
        assert_eq!(texts("", known(Some(90.0), None)), [some(""), some(""), some("90.0")]);
        assert_eq!(texts("", known(None, Some("3B"))), [some(""), some("3B"), None]);
        assert_eq!(texts("4:12", TrackFacts::Analysing), [some("4:12"), some("analysing…"), None]);

        // What goes with the playing deck is marked, each figure by itself.
        let colours = |facts: TrackFacts| -> Vec<bool> {
            let all = figures_of(&visuals, "4:12", facts, Some(&playing));
            all.into_iter().map(|figure| figure.is_some_and(|(_, colour, _)| colour == FITS)).collect()
        };
        assert_eq!(colours(known(Some(124.0), Some("3B"))), [false, false, true]);
        assert_eq!(colours(known(Some(90.0), Some("9A"))), [false, true, false]);
    }

    #[test]
    fn the_list_can_be_sorted_by_other_things_than_the_artist() {
        let (mut b, ctx, paths) = browser("orders");
        b.set_library(made_up_library());
        // Pretend analysis knows four of the five tracks.
        let facts = |path: &Path| {
            let known = |bpm: f64, key: &str| TrackFacts::Known { bpm: Some(bpm), key: Some(key.into()) };
            match path.file_stem().and_then(|name| name.to_str()).unwrap_or_default() {
                "Waterloo" => known(147.2, "10B"),
                "Dancing Queen" => known(100.9, "11B"),
                "Money, Money, Money" => known(121.0, "8A"),
                "Army of Me" => known(84.0, "8A"),
                _ => TrackFacts::Unknown,
            }
        };
        let view = View { facts: &facts, ..quiet_view() };
        draw(&ctx, &mut b, 420.0, &view);
        assert_eq!(listed(&b).len(), 3, "by artist, folded: three headings");
        b.turn(Fold::Group(0));

        // By album: the list is folded again, with nothing open, since
        // what was open was an artist. Unfolded, the tracks are in the
        // order of their files.
        b.set_order(Order::Album);
        draw(&ctx, &mut b, 420.0, &view);
        assert_eq!(listed(&b), ["Arrival (2)", "Greatest (1)", "Post (1)", "Waterloo (1)"]);
        b.set_folded(false);
        assert_eq!(
            listed(&b),
            [
                "Arrival (2)",
                "  Dancing Queen",
                "  Money, Money, Money",
                "Greatest (1)",
                "  Call Me",
                "Post (1)",
                "  Army of Me",
                "Waterloo (1)",
                "  Waterloo"
            ]
        );
        assert_eq!(b.groups[0].detail, "ABBA", "the heading says whose album it is");
        assert_eq!(selected_name(&b).as_deref(), Some("ABBA – Dancing Queen"));
        assert_eq!(b.row_of_mark(mark(&b, "P")), Some(5));

        // The order is remembered, for the next start too.
        assert_eq!(Settings::load(&paths.settings_file()).unwrap().library_order, Order::Album);
        let again = Browser::new(paths.clone(), Some(music()), &ctx);
        assert_eq!(again.order, Order::Album);

        // By tempo: the strip has the tempos there are, and a mark for
        // the tracks of which none is known.
        b.set_order(Order::Tempo);
        draw(&ctx, &mut b, 420.0, &view);
        assert_eq!(listed(&b).len(), 5, "the tempos");
        b.set_folded(false);
        assert_eq!(
            listed(&b),
            [
                "80–89 BPM (1)",
                "  Army of Me",
                "100–109 BPM (1)",
                "  Dancing Queen",
                "120–129 BPM (1)",
                "  Money, Money, Money",
                "140–149 BPM (1)",
                "  Waterloo",
                " (1)",
                "  Call Me"
            ]
        );
        assert_eq!(b.marks, ["80", "100", "120", "140", "?"]);
        assert_eq!(b.row_of_mark(mark(&b, "?")), Some(8));
        // A search in this order: what it finds stays in the order, a
        // single find in one line.
        b.query = "abba".into();
        b.run_search(&facts);
        assert_eq!(listed(&b), ["ABBA – Dancing Queen", "ABBA – Money, Money, Money", "ABBA – Waterloo"]);
        b.query.clear();

        // By key, round the wheel; within a key the slowest first.
        b.set_order(Order::Key);
        draw(&ctx, &mut b, 420.0, &view);
        b.set_folded(false);
        assert_eq!(
            listed(&b),
            [
                "8A (2)",
                "  Army of Me",
                "  Money, Money, Money",
                "10B (1)",
                "  Waterloo",
                "11B (1)",
                "  Dancing Queen",
                " (1)",
                "  Call Me"
            ]
        );
        // Headings fold in every order, every order starts folded, and
        // the list scrolls and draws.
        b.turn(Fold::Group(0));
        assert_eq!(listed(&b).len(), 7);
        for order in Order::ALL {
            b.set_order(order);
            draw(&ctx, &mut b, 420.0, &view);
            assert!(b.folded && b.turned.is_empty());
            assert_eq!(listed(&b).len(), b.groups.len());
            b.turn(Fold::Group(0));
            draw(&ctx, &mut b, 120.0, &view);
            b.set_folded(false);
            b.jump_to(3);
            draw(&ctx, &mut b, 120.0, &view);
            let albums: usize = b.groups.iter().map(|group| group.parts.len()).sum();
            assert_eq!(listed(&b).len(), b.groups.len() + albums + 5);
        }
        // Nothing is known about when the made-up files were made.
        b.set_order(Order::Newest);
        draw(&ctx, &mut b, 420.0, &view);
        assert_eq!(listed(&b).len(), 1, "one heading");
        b.turn(Fold::Group(0));
        assert_eq!(listed(&b).len(), 6, "and under it the five tracks");
    }

    #[test]
    fn only_what_goes_with_the_playing_deck() {
        let (mut b, ctx, _paths) = browser("fits");
        b.set_library(made_up_library());
        let facts = |path: &Path| {
            let known = |bpm: f64, key: &str| TrackFacts::Known { bpm: Some(bpm), key: Some(key.into()) };
            match path.file_stem().and_then(|name| name.to_str()).unwrap_or_default() {
                // Tempo and key go with 126 BPM in 8A.
                "Waterloo" => known(125.0, "8A"),
                // The tempo is out of reach.
                "Dancing Queen" => known(100.0, "8A"),
                // The key clashes.
                "Money, Money, Money" => known(127.0, "3B"),
                // Half the tempo, and a step round the wheel.
                "Army of Me" => known(63.0, "9A"),
                _ => TrackFacts::Unknown,
            }
        };
        let playing = Reference { bpm: 126.0, key: MusicalKey::from_camelot("8A"), range_percent: 8.0 };
        assert!(playing.goes_with(Some(125.0), Some("8A")));
        assert!(!playing.goes_with(Some(125.0), Some("3B")) && !playing.goes_with(Some(125.0), None));
        assert!(!playing.goes_with(None, Some("8A")) && !playing.goes_with(Some(100.0), Some("8A")));

        // Switched on while a deck plays: two tracks are left, each in a
        // line of its own, as after a search.
        let view = View { facts: &facts, reference: Some(playing), ..quiet_view() };
        draw(&ctx, &mut b, 420.0, &view);
        assert_eq!((b.results.len(), listed(&b).len()), (5, 3), "not switched on: everything, folded");
        b.fits = true;
        draw(&ctx, &mut b, 420.0, &view);
        assert_eq!(listed(&b), ["ABBA – Waterloo", "Björk – Army of Me"]);
        assert_eq!(b.results.len(), 2);

        // Together with a search.
        b.query = "army".into();
        b.run_search(&facts);
        assert_eq!(listed(&b), ["Björk – Army of Me"]);
        b.query.clear();

        // The pitch fader moved: the list follows what is playing.
        let slower = Reference { bpm: 104.0, ..playing };
        draw(&ctx, &mut b, 420.0, &View { facts: &facts, reference: Some(slower), ..quiet_view() });
        assert_eq!(listed(&b), ["ABBA – Dancing Queen"]);
        // The key of what is playing is not known: by tempo alone.
        let no_key = Reference { key: None, ..playing };
        assert!(no_key.goes_with(Some(125.0), None));
        draw(&ctx, &mut b, 420.0, &View { facts: &facts, reference: Some(no_key), ..quiet_view() });
        assert_eq!(listed(&b), ["ABBA (2)", "  Money, Money, Money", "  Waterloo", "Björk – Army of Me"]);

        // Nothing plays: nothing is left out, and the list is folded again.
        draw(&ctx, &mut b, 420.0, &View { facts: &facts, ..quiet_view() });
        assert_eq!((b.results.len(), listed(&b).len()), (5, 3));
        assert!(!b.narrowed());
        // A deck starts again: back to what goes with it.
        draw(&ctx, &mut b, 420.0, &view);
        assert_eq!(listed(&b).len(), 2);
        b.fits = false;
        draw(&ctx, &mut b, 420.0, &view);
        assert_eq!((b.results.len(), listed(&b).len()), (5, 3));
    }

    #[test]
    fn the_library_can_have_most_of_the_window() {
        let (mut b, ctx, paths) = browser("wide");
        assert!(!b.wide);
        b.add_to_playlist(0, track("new-order-blue-monday.mp3"));
        b.add_to_playlist(1, track("Sub Folder/track02.mp3"));
        b.set_wide(true);
        // It draws, in a window with room and in one with hardly any, and
        // works as before.
        frame(&ctx, &mut b, Modifiers::NONE, vec![]);
        frame_of_height(&ctx, &mut b, 60.0, Modifiers::NONE, vec![]);
        frame(&ctx, &mut b, Modifiers::COMMAND, vec![key(Key::F, Modifiers::COMMAND)]);
        frame(&ctx, &mut b, Modifiers::NONE, vec![egui::Event::Text("deja".into())]);
        frame(&ctx, &mut b, Modifiers::SHIFT, vec![key(Key::Enter, Modifiers::SHIFT)]);
        assert_eq!(names(&b, 1), ["Beyoncé – Déjà Vu", "Beyoncé – Déjà Vu"]);

        // It is remembered, for the next start too.
        assert!(Settings::load(&paths.settings_file()).unwrap().library_wide);
        let again = Browser::new(paths.clone(), Some(music()), &ctx);
        assert!(again.wide);
        b.set_wide(false);
        assert!(!Settings::load(&paths.settings_file()).unwrap().library_wide);
    }

    #[test]
    fn counts_have_their_thousands_set_apart() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1000), "1,000");
        assert_eq!(grouped(23475), "23,475");
        assert_eq!(grouped(1234567), "1,234,567");
        assert_eq!(found_of(23475, 23475), "23,475");
        assert_eq!(found_of(312, 23475), "312 of 23,475");
    }

    #[test]
    fn tracks_that_go_with_the_playing_deck() {
        let playing = Reference {
            bpm: 126.0,
            key: MusicalKey::from_camelot("8A"),
            range_percent: 8.0,
        };
        // Tempo: within 8 %, as it is or at half or double time.
        assert!(playing.tempo_fits(126.0));
        assert!(playing.tempo_fits(120.0) && playing.tempo_fits(135.0));
        assert!(!playing.tempo_fits(115.0) && !playing.tempo_fits(140.0));
        assert!(playing.tempo_fits(63.0) && playing.tempo_fits(250.0));
        assert!(!playing.tempo_fits(90.0) && !playing.tempo_fits(0.0));
        // Key: the same, the relative major, or a step round the wheel.
        for code in ["8A", "8B", "7A", "9A"] {
            assert!(playing.key_fits(code), "{code}");
        }
        for code in ["10A", "9B", "3A", "nonsense"] {
            assert!(!playing.key_fits(code), "{code}");
        }
        let no_key = Reference { key: None, ..playing };
        assert!(!no_key.key_fits("8A"));
    }

    #[test]
    fn search_filters_use_what_is_known_about_the_tracks() {
        let (mut b, ctx, _paths) = browser("filters");
        // Pretend analysis knows two of the three tracks.
        let facts = |path: &Path| {
            if path.ends_with("new-order-blue-monday.mp3") {
                TrackFacts::Known { bpm: Some(130.0), key: Some("7A".into()) }
            } else if path.ends_with("track02.mp3") {
                TrackFacts::Known { bpm: Some(106.0), key: Some("8A".into()) }
            } else {
                TrackFacts::Unknown
            }
        };
        let found = |b: &mut Browser, query: &str| -> Vec<String> {
            b.query = query.into();
            b.run_search(&facts);
            b.results.iter().map(|&i| b.library.get(i).unwrap().display_name()).collect()
        };
        assert_eq!(found(&mut b, "bpm:125-135"), ["New Order – Blue Monday"]);
        assert_eq!(found(&mut b, "key:8a"), ["Beyoncé – Déjà Vu"]);
        assert_eq!(found(&mut b, "key:7A,8A").len(), 2);
        assert_eq!(found(&mut b, "blue bpm:100-110"), [] as [&str; 0]);
        assert_eq!(found(&mut b, "bpm:").len(), 3, "a filter still being typed filters nothing");
        assert_eq!(found(&mut b, "").len(), 3);
        // Rows with every kind of fact draw: known, on its way, unknown.
        b.add_to_playlist(0, track("new-order-blue-monday.mp3"));
        for facts in [&facts as &dyn Fn(&Path) -> TrackFacts, &|_| TrackFacts::Analysing] {
            let view = View { facts, ..quiet_view() };
            let _ = ctx.run_ui(screen(420.0, Modifiers::NONE, vec![]), |ui| {
                egui::CentralPanel::default().show(ui, |ui| b.ui(ui, &view));
            });
        }
    }

    #[test]
    fn short_clock_format() {
        assert_eq!(short_clock(0.0), "");
        assert_eq!(short_clock(59.4), "0:59");
        assert_eq!(short_clock(59.6), "1:00");
        assert_eq!(short_clock(372.0), "6:12");
    }
}
