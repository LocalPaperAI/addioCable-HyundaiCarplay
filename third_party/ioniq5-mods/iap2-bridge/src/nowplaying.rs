//! NowPlaying metadata + album artwork bridge to OEM AppProjection via /run/iap2bt/cpnp.down.
//!
//! LIVI's iAP2 accessory stack already subscribes to StartNowPlayingUpdates (0x5000, artwork=true),
//! receives NowPlayingUpdate (0x5001) on BringupEvent::Incoming, and receives album artwork bytes
//! on `art_rx`. This module translates both into the exact 64-byte-header + 4-byte-aligned
//! `iAp2Marshal` transactions that `libiAP2AppFramework-2.0.so` / `AppProjection` expect on
//! `/tmp/iAp2Socket`:
//!   - 0x55FB: iAp2ConectionHandleEventNowPlayingUpdate
//!   - 0x5687: iAp2ConectionHandleEventFileTransferUpdate (state=11 FINISH, setup_type=2 ARTWORK)
//!
//! `libcpaac.so` inside AppProjection proxies `/tmp/iAp2Socket`, injects frames arriving on
//! `/run/iap2bt/cpnp.down` (patching the live `app_handle` at header offset 0x3C), and forwards
//! all stock wired iAP2Service traffic transparently.

use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::time::Instant;
use std::sync::{Arc, Mutex};
use iap2_csm::CsmMessage;
use iap2_csm::messages::communications::CallStateUpdate;
use iap2_csm::messages::now_playing::{NowPlayingUpdate, PlaybackStatus};

use crate::log;

const EV_NOW_PLAYING_UPDATE: u32 = 0x55FB;
const EV_FILE_TRANSFER_UPDATE: u32 = 0x5687;
const FT_STATE_FINISH: u32 = 11;
const FT_SETUP_NOWPLAYING_ARTWORK: u32 = 2;
const MAX_ARTWORK_BYTES: usize = 2 * 1024 * 1024;
const TX_QUEUE_CAP: usize = 16;
/// an elapsed time this far from where playback should be is a seek or a restart, not a tick
const SEEK_JUMP_MS: u64 = 3000;

#[derive(Default)]
struct MarshalBuf {
    buf: Vec<u8>,
}

impl MarshalBuf {
    fn new(event_id: u32) -> Self {
        let mut buf = vec![0u8; 64];
        buf[0..4].copy_from_slice(&event_id.to_le_bytes());
        Self { buf }
    }

    fn put_u8(&mut self, v: u8) {
        self.buf.extend_from_slice(&[v, 0, 0, 0]);
    }

    fn put_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn put_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn put_bytes(&mut self, data: &[u8]) {
        self.put_u32(data.len() as u32);
        self.buf.extend_from_slice(data);
        while self.buf.len() & 3 != 0 {
            self.buf.push(0);
        }
    }

    fn put_cstr(&mut self, s: &str) {
        let mut bytes = s.as_bytes().to_vec();
        bytes.push(0);
        self.put_bytes(&bytes);
    }

    fn finish(mut self) -> Vec<u8> {
        let total = self.buf.len() as u32;
        self.buf[0x38..0x3C].copy_from_slice(&total.to_le_bytes());
        self.buf
    }
}

fn status_code(st: PlaybackStatus) -> u8 {
    match st {
        PlaybackStatus::Stopped => 0,
        PlaybackStatus::Playing => 1,
        PlaybackStatus::Paused => 2,
        PlaybackStatus::SeekForward => 3,
        PlaybackStatus::SeekBackward => 4,
    }
}

/// Encode an iAP2 NowPlayingUpdate (0x5001) into an OEM 0x55FB transaction.
pub fn encode_now_playing(u: &NowPlayingUpdate) -> Vec<u8> {
    let mut b = MarshalBuf::new(EV_NOW_PLAYING_UPDATE);

    if let Some(mi) = &u.media_item_attributes {
        b.put_u8(1);
        // 0: persistent_id
        match mi.persistent_id {
            Some(v) => { b.put_u8(1); b.put_u64(v); }
            None => b.put_u8(0),
        }
        // 1: title
        match &mi.title {
            Some(s) => { b.put_u8(1); b.put_cstr(s); }
            None => b.put_u8(0),
        }
        // 2: media_type count
        b.put_u32(0);
        // 3: rating
        b.put_u8(0);
        // 4: duration_ms
        match mi.duration_ms {
            Some(v) => { b.put_u8(1); b.put_u32(v); }
            None => b.put_u8(0),
        }
        // 5: album_pid
        b.put_u8(0);
        // 6: album_title
        match &mi.album {
            Some(s) => { b.put_u8(1); b.put_cstr(s); }
            None => b.put_u8(0),
        }
        // 7..10: track/disc num/cnt
        for _ in 0..4 { b.put_u8(0); }
        // 11: artist_pid
        b.put_u8(0);
        // 12: artist
        match &mi.artist {
            Some(s) => { b.put_u8(1); b.put_cstr(s); }
            None => b.put_u8(0),
        }
        // 13: album_artist_pid
        b.put_u8(0);
        // 14: album_artist
        match &mi.album_artist {
            Some(s) => { b.put_u8(1); b.put_cstr(s); }
            None => b.put_u8(0),
        }
        // 15: genre_pid
        b.put_u8(0);
        // 16: genre
        match &mi.genre {
            Some(s) => { b.put_u8(1); b.put_cstr(s); }
            None => b.put_u8(0),
        }
        // 17..18: composer_pid, composer
        b.put_u8(0); b.put_u8(0);
        // 19..25: 6 boolean flags
        for _ in 0..6 { b.put_u8(0); }
        // 26: artwork_ftid
        match mi.artwork_ftid {
            Some(id) => { b.put_u8(1); b.put_u8(id); }
            None => b.put_u8(0),
        }
        // 27: chapter_count
        b.put_u8(0);
    } else {
        b.put_u8(0);
    }

    if let Some(pb) = &u.playback_attributes {
        b.put_u8(1);
        // 0: playback_status
        match pb.status {
            Some(st) => { b.put_u8(1); b.put_u8(status_code(st)); }
            None => b.put_u8(0),
        }
        // 1: elapsed_ms
        match pb.elapsed_ms {
            Some(v) => { b.put_u8(1); b.put_u32(v); }
            None => b.put_u8(0),
        }
        // 2..4: queue_index, queue_count, queue_chapter_index
        for _ in 0..3 { b.put_u8(0); }
        // 5..6: shuffle, repeat
        b.put_u8(0); b.put_u8(0);
        // 7: app_name
        match &pb.app_name {
            Some(s) => { b.put_u8(1); b.put_cstr(s); }
            None => b.put_u8(0),
        }
        // 8..15: media_lib_uid, itunes_radio (3), speed, set_elapsed, queue_avail, queue_ftid
        for _ in 0..8 { b.put_u8(0); }
        // 16: app_bundle_id
        match &pb.app_bundle_id {
            Some(s) => { b.put_u8(1); b.put_cstr(s); }
            None => b.put_u8(0),
        }
        // 17: trailing flag
        b.put_u8(0);
    } else {
        b.put_u8(0);
    }

    b.finish()
}

/// Encode album artwork bytes into an OEM 0x5687 FileTransferUpdate (FINISH) transaction.
pub fn encode_artwork(buf_id: u8, data: &[u8]) -> Vec<u8> {
    let mut b = MarshalBuf::new(EV_FILE_TRANSFER_UPDATE);
    b.put_u32(FT_STATE_FINISH);
    b.put_u64(data.len() as u64);
    b.put_u8(1);
    b.put_bytes(data);
    b.put_u8(buf_id);
    b.put_u32(FT_SETUP_NOWPLAYING_ARTWORK);
    b.finish()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct NowPlayingSig {
    persistent_id: Option<u64>,
    title: Option<String>,
    duration_ms: Option<u32>,
    album: Option<String>,
    artist: Option<String>,
    album_artist: Option<String>,
    genre: Option<String>,
    artwork_ftid: Option<u8>,
    status: Option<u8>,
    app_name: Option<String>,
    app_bundle_id: Option<String>,
    /// the last elapsed time, and when it came
    pos: Option<(u32, Instant)>,
}

impl NowPlayingSig {
    /// Merge non-elapsed fields from `u` and return `true` iff visible metadata or playback state changed.
    /// Dropping pure `elapsed_ms` ticks (2-3 Hz from iOS) avoids hammering LG's unsynchronized
    /// `QString::operator=` inside `AppProjection` (`iAp2ConectionHandleEventNowPlayingUpdate` -> Signal 6).
    /// A jump away from where playback should be (seek, restart) is passed on: nothing else tells the car.
    #[cfg(test)]
    fn apply(&mut self, u: &NowPlayingUpdate) -> bool {
        self.apply_at(u, Instant::now())
    }

    /// where playback should be at `now`: the last elapsed time, plus the time since while playing
    fn expected_ms(&self, now: Instant) -> Option<u64> {
        let (ms, at) = self.pos?;
        let playing = self.status == Some(status_code(PlaybackStatus::Playing));
        Some(u64::from(ms) + if playing { now.saturating_duration_since(at).as_millis() as u64 } else { 0 })
    }

    fn apply_at(&mut self, u: &NowPlayingUpdate, now: Instant) -> bool {
        let mut next = self.clone();
        if let Some(mi) = &u.media_item_attributes {
            if mi.persistent_id.is_some() || mi.title.is_some() {
                next.persistent_id = mi.persistent_id;
                next.title = mi.title.clone();
                next.duration_ms = mi.duration_ms;
                next.album = mi.album.clone();
                next.artist = mi.artist.clone();
                next.album_artist = mi.album_artist.clone();
                next.genre = mi.genre.clone();
                next.artwork_ftid = mi.artwork_ftid;
            } else {
                if mi.duration_ms.is_some() { next.duration_ms = mi.duration_ms; }
                if mi.album.is_some() { next.album = mi.album.clone(); }
                if mi.artist.is_some() { next.artist = mi.artist.clone(); }
                if mi.album_artist.is_some() { next.album_artist = mi.album_artist.clone(); }
                if mi.genre.is_some() { next.genre = mi.genre.clone(); }
                if mi.artwork_ftid.is_some() { next.artwork_ftid = mi.artwork_ftid; }
            }
        }
        if let Some(pb) = &u.playback_attributes {
            if let Some(st) = pb.status {
                next.status = Some(status_code(st));
            }
            if pb.app_name.is_some() {
                next.app_name = pb.app_name.clone();
            }
            if pb.app_bundle_id.is_some() {
                next.app_bundle_id = pb.app_bundle_id.clone();
            }
        }
        let changed = next != *self;
        let elapsed = u.playback_attributes.as_ref().and_then(|pb| pb.elapsed_ms);
        let expected = self.expected_ms(now);
        // while winding (SeekForward / SeekBackward) the position races on purpose
        let winding = [PlaybackStatus::SeekForward, PlaybackStatus::SeekBackward].map(status_code).map(Some).contains(&self.status);
        let jumped = !winding && matches!((elapsed, expected), (Some(e), Some(x)) if u64::from(e).abs_diff(x) > SEEK_JUMP_MS);
        let new_track = next.persistent_id != self.persistent_id || next.title != self.title;
        next.pos = match elapsed {
            // the place it started from stays, so that the first tick after it is a jump
            Some(_) if winding && next.status == self.status && !new_track => self.pos,
            Some(e) => Some((e, now)),
            None if new_track => None,
            // so that a pause stops the clock where it was
            None => expected.map(|x| (x.min(u64::from(u32::MAX)) as u32, now)),
        };
        *self = next;
        changed || jumped
    }
}

#[derive(Clone)]
pub struct Bridge {
    tx: Option<SyncSender<Vec<u8>>>,
    art_seq: Arc<Mutex<u8>>,
    sig: Arc<Mutex<NowPlayingSig>>,
    drops: Arc<AtomicU64>,
    mute: Option<crate::mute::Events>,
}

impl Bridge {
    pub fn open(fifo_path: &str) -> Self {
        let tx = if std::path::Path::new(fifo_path).exists() {
            match std::fs::OpenOptions::new().read(true).write(true).open(fifo_path) {
                Ok(mut f) => {
                    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(TX_QUEUE_CAP);
                    std::thread::spawn(move || {
                        for txn in rx {
                            let mut rec = (txn.len() as u32).to_be_bytes().to_vec();
                            rec.extend_from_slice(&txn);
                            if let Err(e) = f.write_all(&rec) {
                                log!("nowplaying: fifo write error: {e}");
                            }
                        }
                    });
                    log!("nowplaying: OEM bridge FIFO open at {fifo_path}");
                    Some(tx)
                }
                Err(e) => {
                    log!("nowplaying: cannot open {fifo_path}: {e} - off");
                    None
                }
            }
        } else {
            log!("nowplaying: no FIFO at {fifo_path} - off");
            None
        };
        Self {
            tx,
            art_seq: Arc::new(Mutex::new(0)),
            sig: Arc::new(Mutex::new(NowPlayingSig::default())),
            drops: Arc::new(AtomicU64::new(0)),
            mute: None,
        }
    }

    /// Tell `mute` what plays, and about calls.
    pub fn told_to(mut self, mute: Option<crate::mute::Events>) -> Self {
        self.mute = mute;
        self
    }

    fn tell(&self, ev: crate::mute::Event) {
        if let Some(tx) = &self.mute {
            let _ = tx.send(ev);
        }
    }

    pub fn reset(&self) {
        let mut g = self.sig.lock().unwrap_or_else(|e| e.into_inner());
        *g = NowPlayingSig::default();
        self.tell(crate::mute::Event::NewSession);
    }

    fn enqueue(&self, txn: Vec<u8>) {
        let Some(tx) = &self.tx else { return };
        match tx.try_send(txn) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                let n = self.drops.fetch_add(1, Ordering::Relaxed) + 1;
                if n == 1 || n % 100 == 0 {
                    log!("nowplaying: FIFO queue full, dropped {n} update(s) (AppProjection not draining)");
                }
            }
            Err(TrySendError::Disconnected(_)) => {
                let n = self.drops.fetch_add(1, Ordering::Relaxed) + 1;
                if n == 1 || n % 100 == 0 {
                    log!("nowplaying: FIFO writer disconnected, dropped {n} update(s)");
                }
            }
        }
    }

    pub fn on_frame(&self, msg_id: u16, frame: &[u8]) {
        if msg_id == CallStateUpdate::MSG_ID {
            if let Ok(CallStateUpdate { call_uuid, status: Some(st), .. }) = CallStateUpdate::decode(frame) {
                self.tell(crate::mute::Event::Call { id: call_uuid.unwrap_or_default(), on: st != 0 });
            }
        }
        if msg_id != 0x5001 || (self.tx.is_none() && self.mute.is_none()) {
            return;
        }
        let Ok(update) = NowPlayingUpdate::decode(frame) else {
            return;
        };
        {
            let mut sig = self.sig.lock().unwrap_or_else(|e| e.into_inner());
            if !sig.apply_at(&update, Instant::now()) {
                return;
            }
            self.tell(crate::mute::Event::Media {
                playing: sig.status.map(|s| s == status_code(PlaybackStatus::Playing)),
                what: (sig.app_name.clone(), sig.title.clone()),
            });
        }
        if let Some(mi) = &update.media_item_attributes {
            if mi.title.is_some() || mi.artist.is_some() {
                log!(
                    "nowplaying: title={:?} artist={:?} album={:?} dur={:?}",
                    mi.title.as_deref().unwrap_or(""),
                    mi.artist.as_deref().unwrap_or(""),
                    mi.album.as_deref().unwrap_or(""),
                    mi.duration_ms
                );
            }
        }
        let txn = encode_now_playing(&update);
        self.enqueue(txn);
    }

    pub fn on_artwork(&self, data: Vec<u8>) {
        if self.tx.is_none() || data.is_empty() || data.len() > MAX_ARTWORK_BYTES {
            return;
        }
        let buf_id = {
            let mut g = self.art_seq.lock().unwrap_or_else(|e| e.into_inner());
            *g = g.wrapping_add(1);
            if *g == 0 { *g = 1; }
            *g
        };
        log!("nowplaying: artwork {} bytes (buf_id={buf_id}) -> AppProjection", data.len());
        let txn = encode_artwork(buf_id, &data);
        self.enqueue(txn);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iap2_csm::messages::now_playing::{MediaItemAttributes, PlaybackAttributes};

    #[test]
    fn encodes_now_playing_and_artwork_aligned() {
        let np = NowPlayingUpdate {
            media_item_attributes: Some(MediaItemAttributes {
                persistent_id: Some(42),
                title: Some("Song".into()),
                duration_ms: Some(180_000),
                album: Some("Album".into()),
                artist: Some("Artist".into()),
                album_artist: None,
                genre: None,
                artwork_ftid: Some(1),
            }),
            playback_attributes: Some(PlaybackAttributes {
                status: Some(PlaybackStatus::Playing),
                elapsed_ms: Some(12_000),
                app_name: Some("Spotify".into()),
                app_bundle_id: Some("com.spotify.client".into()),
            }),
        };
        let txn = encode_now_playing(&np);
        assert_eq!(txn.len() % 4, 0);
        assert_eq!(u32::from_le_bytes(txn[0..4].try_into().unwrap()), 0x55FB);
        assert_eq!(u32::from_le_bytes(txn[0x38..0x3C].try_into().unwrap()) as usize, txn.len());

        let art = encode_artwork(3, b"\xff\xd8\xff\xe0test");
        assert_eq!(art.len() % 4, 0);
        assert_eq!(u32::from_le_bytes(art[0..4].try_into().unwrap()), 0x5687);
        assert_eq!(u32::from_le_bytes(art[0x38..0x3C].try_into().unwrap()) as usize, art.len());
    }

    #[test]
    fn bounded_nonblocking_when_pipe_not_drained() {
        let p = std::env::temp_dir().join(format!("iap2bt-np-bounded-{}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);

        let b = Bridge::open(p.to_str().unwrap());
        assert!(b.tx.is_some());

        let frame = NowPlayingUpdate {
            media_item_attributes: None,
            playback_attributes: Some(PlaybackAttributes {
                status: Some(PlaybackStatus::Playing),
                elapsed_ms: Some(1_000),
                app_name: None,
                app_bundle_id: None,
            }),
        }
        .encode();

        let t0 = std::time::Instant::now();
        for _ in 0..40 {
            b.on_artwork(vec![0xAB; 128 * 1024]);
            b.on_frame(0x5001, &frame);
        }
        assert!(t0.elapsed() < std::time::Duration::from_secs(1), "on_artwork/on_frame must not block");
        assert!(b.drops.load(Ordering::Relaxed) > 0, "excess updates must be dropped when pipe is not drained");

        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn deduplicates_elapsed_ms_ticks_and_forwards_real_changes() {
        let mut sig = NowPlayingSig::default();
        let track1 = NowPlayingUpdate {
            media_item_attributes: Some(MediaItemAttributes {
                persistent_id: Some(100),
                title: Some("Groceries".into()),
                duration_ms: Some(218_000),
                album: Some("How I'm Feeling Now".into()),
                artist: Some("Mallrat".into()),
                album_artist: None,
                genre: None,
                artwork_ftid: Some(1),
            }),
            playback_attributes: Some(PlaybackAttributes {
                status: Some(PlaybackStatus::Playing),
                elapsed_ms: Some(0),
                app_name: Some("Apple Music".into()),
                app_bundle_id: Some("com.apple.Music".into()),
            }),
        };
        assert!(sig.apply(&track1), "initial track must be forwarded");

        // 2-3 Hz pure elapsed_ms ticks must all be suppressed
        let start = Instant::now();
        for ms in [500, 1000, 1500, 2000, 45_000] {
            let tick = NowPlayingUpdate {
                media_item_attributes: None,
                playback_attributes: Some(PlaybackAttributes {
                    status: None,
                    elapsed_ms: Some(ms),
                    app_name: None,
                    app_bundle_id: None,
                }),
            };
            assert!(!sig.apply_at(&tick, start + std::time::Duration::from_millis(ms.into())), "elapsed_ms-only tick ({ms} ms) must be dropped");
        }

        // Play -> Pause transition must be forwarded even with no MediaItemAttributes
        let paused = NowPlayingUpdate {
            media_item_attributes: None,
            playback_attributes: Some(PlaybackAttributes {
                status: Some(PlaybackStatus::Paused),
                elapsed_ms: Some(46_000),
                app_name: None,
                app_bundle_id: None,
            }),
        };
        assert!(sig.apply(&paused), "playback status change must be forwarded");
        assert!(!sig.apply(&paused), "duplicate pause state must be suppressed");

        // Track change must be forwarded
        let track2 = NowPlayingUpdate {
            media_item_attributes: Some(MediaItemAttributes {
                persistent_id: Some(101),
                title: Some("Questions".into()),
                duration_ms: Some(200_000),
                album: None,
                artist: Some("Middle Kids".into()),
                album_artist: None,
                genre: None,
                artwork_ftid: Some(2),
            }),
            playback_attributes: None,
        };
        assert!(sig.apply(&track2), "new track must be forwarded");
    }

    #[test]
    fn a_seek_or_restart_is_forwarded_and_steady_playback_is_not() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        let pb = |status, elapsed_ms| NowPlayingUpdate {
            media_item_attributes: None,
            playback_attributes: Some(PlaybackAttributes { status, elapsed_ms, app_name: None, app_bundle_id: None }),
        };
        let tick = |ms| pb(None, Some(ms));
        let mut sig = NowPlayingSig::default();
        assert!(sig.apply_at(&pb(Some(PlaybackStatus::Playing), Some(10_000)), at(0)));
        for k in 1..=120u32 {
            assert!(!sig.apply_at(&tick(10_000 + k * 500), at(u64::from(k) * 500)), "tick {k}");
        }
        assert!(sig.apply_at(&tick(120_000), at(60_500)), "seek");
        assert!(!sig.apply_at(&tick(120_500), at(61_000)));
        assert!(sig.apply_at(&tick(0), at(61_500)), "restart");
        assert!(!sig.apply_at(&tick(2_400), at(63_500)), "a little drift is a tick");
        // paused: the clock stands still, also without an elapsed time in the message
        assert!(sig.apply_at(&pb(Some(PlaybackStatus::Paused), None), at(64_000)));
        assert!(!sig.apply_at(&tick(2_900), at(90_000)));
        assert!(sig.apply_at(&tick(30_000), at(91_000)), "seek while paused");
        assert!(sig.apply_at(&pb(Some(PlaybackStatus::SeekForward), Some(30_000)), at(92_000)));
        assert!(!sig.apply_at(&tick(60_000), at(92_500)), "winding");
        // it ends without a word about where: the next tick says it, once
        assert!(sig.apply_at(&pb(Some(PlaybackStatus::Playing), None), at(93_000)));
        assert!(sig.apply_at(&tick(90_500), at(93_500)), "where winding ended");
        assert!(!sig.apply_at(&tick(91_000), at(94_000)));
    }
}
