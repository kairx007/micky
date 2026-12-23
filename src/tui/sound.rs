//! Loads and plays recordings for the Listen screen.

use std::thread::JoinHandle;

use crate::error::{MickyError, Result};
use crate::playback::{self, Loaded, Player, Version};
use crate::tui::app::{Action, App};
use crate::tui::screens::listen::Playable;
use crate::types::SessionRecord;
use crate::{history, paths};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PlayerCmd {
    Select(usize, Version),
    Play(bool),
    /// By this many seconds.
    Skip(f64),
}

/// At most one of the two exists.
#[derive(Default)]
pub struct Sound {
    /// Reading files and measuring loudness take too long for the thread that draws.
    loading: Option<JoinHandle<Result<Loaded>>>,
    player: Option<Player>,
}

impl Sound {
    pub fn load(&mut self, session: SessionRecord) {
        self.close();
        self.loading = Some(std::thread::spawn(move || {
            let dir = history::session_dir(&paths::data_dir()?, &session.id);
            playback::load(&dir, &session, playback::output_rate()?)
        }));
    }

    pub fn close(&mut self) {
        // What is still loading ends by itself and is dropped.
        *self = Sound::default();
    }

    pub fn control(&self, cmd: PlayerCmd) {
        let Some(player) = &self.player else {
            return;
        };
        match cmd {
            PlayerCmd::Select(track, version) => player.select(track, version),
            PlayerCmd::Play(playing) => player.set_playing(playing),
            PlayerCmd::Skip(secs) => player.skip(secs),
        }
    }

    /// Tells the app what happened since the last call.
    pub fn update(&mut self, app: &mut App) -> Vec<Action> {
        if let Some(loading) = self.loading.take_if(|l| l.is_finished()) {
            let failed = |_| Err(MickyError::Other("loading the recordings failed".into()));
            let opened = loading.join().unwrap_or_else(failed).and_then(open);
            return app.on_loaded(match opened {
                Ok((player, playable)) => {
                    self.player = Some(player);
                    Ok(playable)
                }
                Err(e) => Err(e.to_string()),
            });
        }
        let Some(player) = &self.player else {
            return vec![];
        };
        if player.has_failed() {
            self.close();
            return app.on_loaded(Err("the sound output stopped. Leave and come back.".into()));
        }
        app.listen.position = player.position();
        vec![]
    }
}

fn open(loaded: Loaded) -> Result<(Player, Playable)> {
    let has_optimised = loaded.tracks.iter().map(|t| t.optimised.is_some());
    let tracks = loaded.mics.into_iter().zip(has_optimised).collect();
    let player = Player::open(loaded.tracks, loaded.rate)?;
    let duration = player.duration();
    Ok((player, Playable { tracks, duration }))
}
