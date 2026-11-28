//! The session's pictures: avatars, emoji, attachments and the server's own, by upload hash,
//! decoded small enough for the box they are drawn in and kept within a budget.
//!
//! Drawing reads them through a shared `&Session`: a picture not here yet is noted as loading and
//! handed to a task the session runs (`Session::new`), which fetches and decodes it and draws again
//! once it lands. So a view asks for faces while it renders without updating the session for each.

use super::Session;
use crate::core::api::{Api, ApiError};
use crate::core::cache::Cache;
use crate::core::lru::Lru;
use crate::core::types::*;
use crate::core::{self};
use crate::picture::{decode_bgra, decode_picture};
use gpui::{Context, RenderImage, Task};
use std::cell::RefCell;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What decoded pictures may hold before the least recently drawn are let go: attachments, emoji
/// and server pictures, then faces, which are small and many.
const PICTURE_BUDGET: usize = 160 << 20;
const AVATAR_BUDGET: usize = 32 << 20;
/// Pictures are decoded at most twice the biggest box they are drawn in (an attachment's
/// 420 × 300), so a huge upload costs a thumbnail's worth of memory.
const THUMBNAIL: (u32, u32) = (840, 600);
/// What a face is decoded to: the largest place one is drawn (a profile card) at a sharp screen's
/// density. At attachment size a server's worth of avatars filled the picture budget.
const AVATAR: (u32, u32) = (192, 192);
/// The lightbox gets the picture at its own size, up to this on either side.
const FULL: (u32, u32) = (4096, 4096);

#[derive(Clone)]
pub enum Picture {
    Loading,
    Ready(Arc<RenderImage>),
    Failed,
}

/// A picture's frames, each its own image, stepped by the clock rather than by GPUI. GPUI's `img`
/// animates a many-framed image by asking for a new frame on every display refresh, which draws
/// the whole chat again at 60-144 Hz for a GIF that changes ten times a second; `Session::picture`
/// hands out the frame due now and notes when the next one is (`take_frame_due`).
pub struct Frames {
    images: Vec<Arc<RenderImage>>,
    /// When each frame ends, in ms from the start of a loop.
    ends: Vec<u32>,
}

impl Frames {
    fn still(image: Arc<RenderImage>) -> Frames {
        Frames { images: vec![image], ends: vec![0] }
    }

    /// The frame showing at `now`, and when it gives way to the next. Every copy of a GIF keeps
    /// one clock, so they move together.
    fn at(&self, now: Instant) -> (&Arc<RenderImage>, Option<Instant>) {
        static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let total = *self.ends.last().unwrap_or(&0);
        if self.images.len() < 2 || total == 0 {
            return (&self.images[0], None);
        }
        let epoch = *EPOCH.get_or_init(|| now);
        let (i, left) = frame_at(&self.ends, now.saturating_duration_since(epoch).as_millis());
        (&self.images[i], Some(now + Duration::from_millis(left as u64)))
    }
}

/// Which frame shows `since` ms into the animation, and for how many ms more.
fn frame_at(ends: &[u32], since: u128) -> (usize, u32) {
    let total = *ends.last().unwrap_or(&0);
    let into = (since % total.max(1) as u128) as u32;
    let i = ends.partition_point(|&end| end <= into).min(ends.len() - 1);
    (i, ends[i] - into)
}

/// A picture as the session holds it.
enum Slot {
    Loading,
    Ready(Arc<Frames>),
    /// `retry_at: None` when trying again would not help (not a picture, gone from the server).
    Failed {
        retry_at: Option<Instant>,
        tries: u32,
    },
}

/// Where a picture's bytes come from: the public uploads, or a private conversation, sealed under a
/// key of its own that only its message carries.
#[derive(Clone)]
pub enum Fetch {
    Public,
    Sealed { conversation: ConversationId, file: SealedFile },
}

impl Fetch {
    /// How an attachment of this message is fetched.
    pub fn of(m: &Message) -> Fetch {
        match (m.room(), m.private.as_ref().and_then(|p| p.file.clone())) {
            (Room::Dm(conversation), Some(file)) => Fetch::Sealed { conversation, file },
            _ => Fetch::Public,
        }
    }
}

/// Which size a picture is decoded to, and so which shelf it is kept on: the same file drawn as a
/// face and as an attachment is two entries.
#[derive(Clone, Copy, Debug)]
pub(super) enum Size {
    Thumbnail,
    Avatar,
}

impl Size {
    fn fit(self) -> (u32, u32) {
        match self {
            Size::Thumbnail => THUMBNAIL,
            Size::Avatar => AVATAR,
        }
    }
}

/// Something for the session's picture task to do with an update in hand.
pub(super) enum Job {
    /// A picture drawn but not here: fetch and decode it.
    Load { size: Size, hash: Arc<str>, how: Fetch, tries: u32 },
    /// A picture let go while asking for another, to be dropped from the GPU.
    Drop(Arc<Frames>),
}

/// The decoded pictures, by hash, and when the soonest animated frame handed out gives way.
struct Shelves {
    thumbnails: Lru<Arc<str>, Slot>,
    avatars: Lru<Arc<str>, Slot>,
    /// When the soonest animated frame handed out since `take_frame_due` gives way to the next.
    frame_due: Option<Instant>,
}

impl Shelves {
    fn of(&mut self, size: Size) -> &mut Lru<Arc<str>, Slot> {
        match size {
            Size::Thumbnail => &mut self.thumbnails,
            Size::Avatar => &mut self.avatars,
        }
    }
}

pub(super) struct Pictures {
    /// Behind a cell so that drawing, with only a shared session, can mark a picture used and
    /// note what is missing.
    shelves: RefCell<Shelves>,
    /// To the session's picture task (`Session::picture_job`).
    jobs: async_channel::Sender<Job>,
    /// Who this session is to the shared cache, which keeps every session's pictures apart.
    pub(super) keep_owner: u64,
    /// A draw for pictures that landed is already scheduled (`notify_pictures`).
    landing: bool,
}

impl Pictures {
    pub(super) fn new(jobs: async_channel::Sender<Job>) -> Pictures {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Pictures {
            shelves: RefCell::new(Shelves { thumbnails: Lru::new(PICTURE_BUDGET), avatars: Lru::new(AVATAR_BUDGET), frame_due: None }),
            jobs,
            keep_owner: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            landing: false,
        }
    }

    /// The picture as it is here, marked as just drawn; one not here (or due another try) is
    /// marked loading and handed to the picture task, with `how` to fetch it.
    fn look(&self, size: Size, hash: &str, how: impl FnOnce() -> Fetch) -> Picture {
        let mut shelves = self.shelves.borrow_mut();
        let shelves = &mut *shelves;
        let shelf = match size {
            Size::Thumbnail => &mut shelves.thumbnails,
            Size::Avatar => &mut shelves.avatars,
        };
        let tries = match shelf.get(hash) {
            Some(Slot::Loading) => return Picture::Loading,
            Some(Slot::Ready(frames)) => {
                let (img, next) = frames.at(Instant::now());
                if let Some(next) = next {
                    shelves.frame_due = Some(shelves.frame_due.map_or(next, |d| d.min(next)));
                }
                return Picture::Ready(img.clone());
            }
            Some(Slot::Failed { retry_at: Some(at), tries }) if Instant::now() >= *at => *tries,
            Some(Slot::Failed { .. }) => return Picture::Failed,
            None => 0,
        };
        let hash: Arc<str> = hash.into();
        for old in shelf.insert(hash.clone(), Slot::Loading, 0) {
            if let Slot::Ready(frames) = old {
                let _ = self.jobs.try_send(Job::Drop(frames));
            }
        }
        let _ = self.jobs.try_send(Job::Load { size, hash, how: how(), tries });
        Picture::Loading
    }
}

impl Session {
    /// Draws again once a burst of pictures has landed, not once for each: opening a channel
    /// brings thirty faces and attachments within moments, and each used to be a whole frame of
    /// the window.
    fn notify_pictures(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.pictures.landing, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(40)).await;
            let _ = this.update(cx, |s, cx| {
                s.pictures.landing = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// The picture behind a hash, small enough for any box it is drawn in, loading it in the
    /// background the first time it is asked for (and again later if that failed).
    pub fn picture(&self, hash: &str) -> Picture {
        self.pictures.look(Size::Thumbnail, hash, || Fetch::Public)
    }

    /// As `picture`, from wherever the attachment lives: a sealed one is fetched from its
    /// conversation and opened here, off the UI thread. The disk cache keeps it sealed.
    pub fn picture_from(&self, hash: &str, how: &Fetch) -> Picture {
        self.pictures.look(Size::Thumbnail, hash, || how.clone())
    }

    pub fn avatar(&self, user: UserId) -> Option<Arc<RenderImage>> {
        let hash = self.users.get(&user)?.avatar_hash.as_deref()?;
        match self.pictures.look(Size::Avatar, hash, || Fetch::Public) {
            Picture::Ready(img) => Some(img),
            _ => None,
        }
    }

    /// The server's picture, once it has loaded.
    pub fn server_picture(&self) -> Option<Arc<RenderImage>> {
        match self.picture(self.server_icon()?) {
            Picture::Ready(img) => Some(img),
            _ => None,
        }
    }

    /// When an animated picture handed out since the last call changes frame: whoever drew it
    /// draws again then.
    pub fn take_frame_due(&self) -> Option<Instant> {
        self.pictures.shelves.borrow_mut().frame_due.take()
    }

    /// What the picture task was handed (see `Pictures::look`).
    pub(super) fn picture_job(&mut self, job: Job, cx: &mut Context<Self>) {
        match job {
            Job::Drop(frames) => {
                for img in &frames.images {
                    cx.drop_image(img.clone(), None);
                }
            }
            Job::Load { size, hash, how, tries } => self.load_picture(size, hash, how, tries, cx),
        }
    }

    fn load_picture(&mut self, size: Size, hash: Arc<str>, how: Fetch, tries: u32, cx: &mut Context<Self>) {
        let (api, cache, h, fit) = (self.api.clone(), self.cache.clone(), hash.to_string(), size.fit());
        cx.spawn(async move |this, cx| {
            let got = core::run(fetch_attachment(api, cache, h, how, true)).await;
            let (slot, cost) = match got {
                Ok((bytes, ct)) => match cx.background_executor().spawn(async move { decode_frames(&bytes, &ct, fit) }).await {
                    Ok((frames, cost)) => (Slot::Ready(Arc::new(frames)), cost),
                    Err(e) => {
                        log::info!("picture {hash} ({size:?}) did not decode: {e}");
                        (Slot::Failed { retry_at: None, tries }, 0)
                    }
                },
                Err(e) if matches!(e.code, ErrorCode::NoSuchFile | ErrorCode::FileTooLarge) => (Slot::Failed { retry_at: None, tries }, 0),
                Err(e) => {
                    log::info!("picture {hash} ({size:?}) did not load: {e}");
                    (Slot::Failed { retry_at: Some(Instant::now() + retry_after(tries)), tries: tries + 1 }, 0)
                }
            };
            let retry = matches!(slot, Slot::Failed { retry_at: Some(_), .. });
            let stored = this.update(cx, |s, cx| {
                s.put_picture(size, hash, slot, cost, cx);
                s.notify_pictures(cx);
            });
            if stored.is_err() || !retry {
                return;
            }
            // Draw again once the wait is over, so whoever shows it asks again.
            cx.background_executor().timer(retry_after(tries)).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn put_picture(&mut self, size: Size, hash: Arc<str>, slot: Slot, cost: usize, cx: &mut Context<Self>) {
        for old in self.pictures.shelves.get_mut().of(size).insert(hash, slot, cost) {
            if let Slot::Ready(frames) = old {
                for img in &frames.images {
                    cx.drop_image(img.clone(), None);
                }
            }
        }
    }

    /// The picture at its own size (to `FULL`), for the lightbox. Not kept here: whoever asked
    /// drops it from the GPU when done.
    pub fn full_picture(&self, hash: &str, how: Fetch, cx: &mut Context<Self>) -> Task<Option<Arc<RenderImage>>> {
        let (api, cache, h) = (self.api.clone(), self.cache.clone(), hash.to_string());
        cx.spawn(async move |_, cx| {
            let (bytes, ct) = core::run(fetch_attachment(api, cache, h, how, true)).await.ok()?;
            cx.background_executor().spawn(async move { decode_picture(&bytes, &ct, FULL) }).await.ok().map(|(img, _)| img)
        })
    }

    /// An attachment's bytes as they were sent (opened, if it was sealed), to save to disk.
    pub fn attachment(&self, hash: &str, how: Fetch) -> impl Future<Output = Result<Arc<Vec<u8>>, ApiError>> + use<> {
        let (api, cache, h) = (self.api.clone(), self.cache.clone(), hash.to_string());
        async move { core::run(fetch_attachment(api, cache, h, how, false)).await.map(|(bytes, _)| bytes) }
    }
}

/// An attachment's bytes and type: from the cache or the server, and opened when sealed. Sealed
/// files are cached as they came, so what this computer keeps on disk is ciphertext too. A
/// `picture`, to be drawn, is refused past `api::PICTURE_BYTES` instead of being held whole.
async fn fetch_attachment(api: Api, cache: Cache, hash: String, how: Fetch, picture: bool) -> Result<(Arc<Vec<u8>>, String), ApiError> {
    match how {
        Fetch::Public if picture => cache.fetch(&hash, || api.download_picture(&hash)).await,
        Fetch::Public => cache.get(&api, &hash).await,
        Fetch::Sealed { conversation, file } => {
            let (sealed, _) = if picture {
                cache.fetch(&hash, || api.download_sealed_picture(conversation, &hash)).await?
            } else {
                cache.fetch(&hash, || api.download_sealed(conversation, &hash)).await?
            };
            let opened = crate::core::crypto::unb64(&file.key)
                .and_then(|k| <[u8; 32]>::try_from(k).ok())
                .and_then(|k| crate::core::crypto::open_file(&k, &sealed));
            match opened {
                Some(plain) => Ok((Arc::new(plain), file.mime)),
                None => Err(ApiError::local(ErrorCode::Corrupt, tr!("That file did not open.", "Esse arquivo não abriu."))),
            }
        }
    }
}

/// How long to wait before loading a picture again after `tries` failures: 2 s, doubling, to a
/// minute.
fn retry_after(tries: u32) -> Duration {
    Duration::from_secs((2u64 << tries.min(5)).min(60))
}

/// As `decode_picture`, with each frame its own image, for `Frames` to step through.
fn decode_frames(bytes: &[u8], content_type: &str, fit: (u32, u32)) -> anyhow::Result<(Frames, usize)> {
    let (frames, cost) = decode_bgra(bytes, content_type, fit)?;
    let mut out = Frames { images: Vec::with_capacity(frames.len()), ends: Vec::with_capacity(frames.len()) };
    let mut end = 0u32;
    for frame in frames {
        let (n, d) = frame.delay().numer_denom_ms();
        // As browsers do: a GIF that asks for no delay at all (or 10 ms) plays at 10 per second.
        let ms = n.checked_div(d).unwrap_or(0);
        end = end.saturating_add(if ms < 20 { 100 } else { ms });
        out.images.push(Arc::new(RenderImage::new(smallvec::smallvec![frame])));
        out.ends.push(end);
    }
    if out.images.len() == 1 {
        return Ok((Frames::still(out.images.remove(0)), cost));
    }
    Ok((out, cost))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn animation_frames_follow_their_delays_and_loop() {
        let ends = [100, 150, 400];
        assert_eq!(frame_at(&ends, 0), (0, 100));
        assert_eq!(frame_at(&ends, 99), (0, 1));
        assert_eq!(frame_at(&ends, 100), (1, 50));
        assert_eq!(frame_at(&ends, 399), (2, 1));
        assert_eq!(frame_at(&ends, 400), (0, 100));
        assert_eq!(frame_at(&ends, 4_000_120), (1, 30));
    }

    #[test]
    fn retries_back_off_to_a_minute() {
        assert_eq!(retry_after(0), Duration::from_secs(2));
        assert_eq!(retry_after(2), Duration::from_secs(8));
        assert_eq!(retry_after(9), Duration::from_secs(60));
    }
}
