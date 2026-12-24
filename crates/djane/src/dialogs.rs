//! The system's file dialogs, without holding up the window.
//!
//! A dialog that is simply "run" keeps the window from drawing and from
//! doing anything else until it is closed: playheads stand still, a
//! controller's buttons are not acted on, a lost audio device is not
//! noticed. So a dialog is opened and left to itself, and looked at once a
//! frame for its answer.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use djane_engine::DeckId;
use eframe::egui;

/// What a dialog is asking for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// A track to put on a deck.
    TrackFor(DeckId),
    /// The folder the library is built from.
    MusicFolder,
    /// A playlist file to open as a deck's playlist (the deck's index).
    PlaylistToOpen(usize),
    /// Where to save a copy of a deck's playlist.
    PlaylistCopy(usize),
}

type Answer = Pin<Box<dyn Future<Output = Option<PathBuf>>>>;

/// Wakes the window when a dialog has been answered.
struct Redraw(egui::Context);

impl Wake for Redraw {
    fn wake(self: Arc<Self>) {
        self.0.request_repaint();
    }
}

/// The dialog that is open, if one is. One at a time.
#[derive(Default)]
pub struct Dialogs {
    open: Option<(Asked, Answer)>,
}

impl Dialogs {
    #[cfg(test)]
    fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Open a dialog. Nothing happens if one is open already.
    pub fn ask(&mut self, what: Asked) {
        if self.open.is_some() {
            return;
        }
        let dialog = rfd::AsyncFileDialog::new();
        let playlists = ["m3u8", "m3u"];
        // Each of these opens the dialog at once and hands back its answer
        // to wait for.
        let answer: Answer = match what {
            Asked::TrackFor(_) => chosen(dialog.add_filter("MP3 audio", &["mp3"]).pick_file()),
            Asked::MusicFolder => chosen(dialog.set_title("Music folder").pick_folder()),
            Asked::PlaylistToOpen(_) => chosen(dialog.add_filter("Playlist", &playlists).pick_file()),
            Asked::PlaylistCopy(deck) => {
                let letter = DeckId::ALL.get(deck).map_or("a", |d| d.letter()).to_lowercase();
                let name = format!("playlist-{letter}.m3u8");
                chosen(dialog.add_filter("Playlist", &playlists).set_file_name(name).save_file())
            }
        };
        self.open = Some((what, answer));
    }

    /// Once a frame: what was chosen in the dialog, if it has just been
    /// answered. A dialog that was cancelled is simply closed.
    pub fn poll(&mut self, ctx: &egui::Context) -> Option<(Asked, PathBuf)> {
        let (what, answer) = self.open.as_mut()?;
        let waker = Waker::from(Arc::new(Redraw(ctx.clone())));
        match answer.as_mut().poll(&mut Context::from_waker(&waker)) {
            Poll::Pending => None,
            Poll::Ready(chosen) => {
                let what = *what;
                self.open = None;
                chosen.map(|path| (what, path))
            }
        }
    }
}

/// A dialog's answer as a path.
fn chosen(dialog: impl Future<Output = Option<rfd::FileHandle>> + 'static) -> Answer {
    Box::pin(async move { dialog.await.map(|file| file.path().to_path_buf()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer that comes after it has been looked at `after` times.
    struct Later(u32, Option<PathBuf>);

    impl Future for Later {
        type Output = Option<PathBuf>;
        fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
            if self.0 == 0 {
                return Poll::Ready(self.1.take());
            }
            self.0 -= 1;
            Poll::Pending
        }
    }

    #[test]
    fn an_answer_is_handed_on_once_and_a_cancelled_dialog_just_closes() {
        let ctx = egui::Context::default();
        let mut dialogs = Dialogs::default();
        assert!(!dialogs.is_open() && dialogs.poll(&ctx).is_none());

        let asked = Asked::TrackFor(DeckId::B);
        dialogs.open = Some((asked, Box::pin(Later(2, Some("/music/a.mp3".into())))));
        // Open, and not answered for two frames: the window carries on.
        assert!(dialogs.poll(&ctx).is_none() && dialogs.poll(&ctx).is_none());
        assert!(dialogs.is_open());
        assert_eq!(dialogs.poll(&ctx), Some((asked, PathBuf::from("/music/a.mp3"))));
        assert!(!dialogs.is_open() && dialogs.poll(&ctx).is_none());

        // Cancelled: no answer, and the dialog is gone.
        dialogs.open = Some((Asked::MusicFolder, Box::pin(Later(0, None))));
        assert!(dialogs.poll(&ctx).is_none());
        assert!(!dialogs.is_open());
    }
}
