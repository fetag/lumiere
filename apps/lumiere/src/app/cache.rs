//! Texture and metadata caches, decode scheduling, and eviction budgets.

use super::*;
use crate::loader::Reply;

pub struct ThumbEntry {
    pub texture: TextureHandle,
    pub width: u32,
    pub height: u32,
}

pub struct FullEntry {
    pub texture: TextureHandle,
    pub width: u32,
    pub height: u32,
    /// Bytes of the uploaded texture (clamped), not of the decoded original.
    pub bytes: usize,
    /// 已上傳 texture 的最長邊，供 SVG 放大時判斷是否需要重新渲染。
    pub texture_side: u32,
}

#[derive(Default)]
pub struct Caches {
    thumbs: HashMap<(PathBuf, u32), ThumbEntry>,
    thumbs_order: VecDeque<(PathBuf, u32)>,
    /// Largest cached thumbnail/preview size per path, so the viewer's
    /// Tier-0 placeholder lookup is O(1) instead of a full scan of every
    /// cached thumbnail on each loading frame.
    thumb_best: HashMap<PathBuf, u32>,
    fulls: HashMap<PathBuf, FullEntry>,
    fulls_order: VecDeque<PathBuf>,
    infos: HashMap<PathBuf, Info>,
    thumb_bytes: usize,
    full_bytes: usize,
    pub pending: HashSet<(Kind, PathBuf, u32)>,
    /// Paths with a `Kind::Full` request in `pending`, for O(1) lookup.
    pending_fulls: HashSet<PathBuf>,
    /// Full-size decodes that failed: re-requesting them every frame would put
    /// the viewer into the same Loading-flicker loop as the eviction bug.
    failed_fulls: HashSet<PathBuf>,
    /// Thumbnail and preview decodes that failed: the grid and the preview
    /// pane would otherwise re-request the broken picture on every frame.
    failed_thumbs: HashSet<(PathBuf, u32)>,
    /// Prefetched full-size replies held back to the next frame so uploading
    /// several big textures at once never causes a frame drop.
    deferred_replies: VecDeque<Reply>,
    /// GPU renderer for `.glb` thumbnails/previews (models feature only).
    #[cfg(feature = "models")]
    model_thumbs: Option<crate::model_thumbs::ModelThumbService>,
}

pub(super) const MAX_THUMBS: usize = 4000;
pub(super) const MAX_FULLS: usize = 24;
/// Resident RGBA budgets, so a folder with thousands of images cannot grow the
/// texture cache without bound. With screen-LOD (~20 MB/image), 384 MB holds
/// ~15–20 instant-switch full textures in GPU memory at once.
pub(super) const MAX_THUMB_BYTES: usize = 96 * 1024 * 1024;
pub(super) const MAX_FULL_BYTES: usize = 384 * 1024 * 1024;
/// Longest side of an uploaded full-size texture (~144 MB RGBA at the
/// limit). Shared with the worker side so the two cannot drift apart.
pub(crate) const MAX_FULL_TEXTURE_SIDE: u32 = lumiere_desktop::imaging::MAX_FULL_SIDE;
/// Limit how many background prefetched full-size textures upload in a single
/// frame so rapid navigation stays silky smooth.
const MAX_PREFETCH_UPLOADS_PER_FRAME: usize = 2;

pub(super) fn rgba_bytes(width: u32, height: u32) -> usize {
    width as usize * height as usize * 4
}

impl Caches {
    pub fn thumb(&self, path: &Path, size: u32) -> Option<&ThumbEntry> {
        self.thumbs.get(&(path.to_path_buf(), size))
    }

    /// Largest already-cached thumbnail or preview for `path`, used as a 0 ms
    /// Tier-0 placeholder while the viewer's full-size decode is in flight.
    pub fn any_thumb(&self, path: &Path) -> Option<&ThumbEntry> {
        let size = *self.thumb_best.get(path)?;
        self.thumbs.get(&(path.to_path_buf(), size))
    }

    /// Whether a full-size decode for `path` is already queued or in flight,
    /// so the viewer does not re-scan `pending` every frame.
    pub fn has_pending_full(&self, path: &Path) -> bool {
        self.pending_fulls.contains(path)
    }

    pub fn has_deferred(&self) -> bool {
        !self.deferred_replies.is_empty()
    }

    pub fn full(&self, path: &Path) -> Option<&FullEntry> {
        self.fulls.get(path)
    }

    pub fn full_failed(&self, path: &Path) -> bool {
        self.failed_fulls.contains(path)
    }

    pub fn thumb_failed(&self, path: &Path, size: u32) -> bool {
        self.failed_thumbs.contains(&(path.to_path_buf(), size))
    }

    /// Forget failed decodes, e.g. after a refresh: the file may have changed.
    pub fn clear_failures(&mut self) {
        self.failed_fulls.clear();
        self.failed_thumbs.clear();
    }

    /// Attach the GPU renderer for `.glb` thumbnails (models feature only).
    #[cfg(feature = "models")]
    pub fn attach_model_thumbs(&mut self, service: crate::model_thumbs::ModelThumbService) {
        self.model_thumbs = Some(service);
    }

    /// Format + EXIF without decoding pixels, cached because the preview pane
    /// asks for it every frame.
    pub fn info(&mut self, path: &Path) -> Info {
        if let Some(info) = self.infos.get(path) {
            return info.clone();
        }
        let info = imaging::info(path);
        self.infos.insert(path.to_path_buf(), info.clone());
        info
    }

    /// Requests dropped by the loader never come back as replies, so their
    /// pending markers must be released or the paths are never decoded again.
    pub fn abandon(&mut self, dropped: &[Request]) {
        for request in dropped {
            self.pending
                .remove(&(request.kind, request.path.clone(), request.size));
            if request.kind == Kind::Full {
                self.pending_fulls.remove(&request.path);
            }
        }
    }

    pub fn request(&mut self, loader: &Loader, kind: Kind, path: &Path, size: u32) {
        self.queue_work(loader, kind, path, size, false);
    }

    /// Same de-duplication as [`Self::request`], but the work goes to the back
    /// of the queue: used for images that are not on screen yet.
    pub fn prefetch(&mut self, loader: &Loader, kind: Kind, path: &Path, size: u32) {
        self.queue_work(loader, kind, path, size, true);
    }

    fn queue_work(&mut self, loader: &Loader, kind: Kind, path: &Path, size: u32, back: bool) {
        let key = (kind, path.to_path_buf(), size);
        if self.pending.contains(&key) {
            return;
        }
        // A thumbnail or preview that already failed is not retried on every
        // frame: the failure stays noted until the folder is rescanned.
        if matches!(kind, Kind::Thumb | Kind::Preview)
            && self.failed_thumbs.contains(&(path.to_path_buf(), size))
        {
            return;
        }
        if self.pending.len() > 512 {
            return;
        }
        // Model thumbnails/previews go to the GPU service, not the image
        // loader (it cannot decode `.glb`). `is_model` is false when the
        // models feature is off, so this is a no-op there.
        #[cfg(feature = "models")]
        if imaging::is_model(path) && matches!(kind, Kind::Thumb | Kind::Preview) {
            if let Some(service) = &self.model_thumbs {
                service.submit(kind, path.to_path_buf(), size);
                self.pending.insert(key);
                return;
            }
        }
        if back {
            loader.submit_prefetch(kind, path.to_path_buf(), size);
        } else {
            loader.submit(kind, path.to_path_buf(), size);
        }
        if kind == Kind::Full {
            self.pending_fulls.insert(path.to_path_buf());
        }
        self.pending.insert(key);
    }

    /// Move a full-size entry to the back of the LRU so the image actually on
    /// screen is never the one evicted by `trim` — otherwise the viewer and its
    /// neighbour prefetch chase each other and the picture flickers.
    pub fn protect_full(&mut self, path: &Path) {
        if !self.fulls.contains_key(path) {
            return;
        }
        if let Some(at) = self.fulls_order.iter().position(|k| k == path) {
            let key = self.fulls_order.remove(at).expect("position found");
            self.fulls_order.push_back(key);
        }
    }

    /// Move finished decodes into the texture caches. Returns how many arrived.
    /// `protect` is the picture currently on screen: it is moved to the back of
    /// the LRU before eviction so a prefetch landing behind it cannot push the
    /// displayed image out (the classic viewer flicker).
    pub fn pump(&mut self, ctx: &Context, loader: &Loader, protect: Option<&Path>) -> usize {
        let mut incoming: Vec<Reply> = self.deferred_replies.drain(..).collect();
        incoming.extend(loader.drain(32));
        #[cfg(feature = "models")]
        if let Some(service) = &mut self.model_thumbs {
            incoming.extend(service.drain(24));
        }
        // Upload the currently displayed image first so prefetch arrivals can
        // never delay the picture the user is looking at, and cap non-current
        // full uploads per frame so rapid paging never drops frames.
        let mut replies = Vec::with_capacity(incoming.len());
        let mut prefetch_fulls = 0usize;
        for reply in incoming {
            let is_current_full = reply.request.kind == Kind::Full
                && protect.is_some_and(|p| p == reply.request.path.as_path());
            if is_current_full {
                replies.insert(0, reply);
            } else if reply.request.kind == Kind::Full {
                if prefetch_fulls < MAX_PREFETCH_UPLOADS_PER_FRAME {
                    prefetch_fulls += 1;
                    replies.push(reply);
                } else {
                    self.deferred_replies.push_back(reply);
                }
            } else {
                replies.push(reply);
            }
        }
        let arrived = replies.len();
        for reply in replies {
            let request = reply.request;
            self.pending
                .remove(&(request.kind, request.path.clone(), request.size));
            if request.kind == Kind::Full {
                self.pending_fulls.remove(&request.path);
            }
            let built = match reply.result {
                Ok(decoded) => {
                    // The logical display dimensions are the *original* image
                    // size (the texture itself may be the clamped upload):
                    // `original_size` carries the true dimensions for
                    // reduced/SVG decodes, otherwise the decoded size. Read
                    // this before `scaled` consumes the buffer.
                    let (width, height) = decoded
                        .original_size
                        .map_or((decoded.width, decoded.height), |(w, h)| (w, h));
                    // Never hand the GPU a texture bigger than it advertises:
                    // an oversized upload fails, the cache entry never sticks and
                    // the viewer re-requests the same picture every frame.
                    let max_side = ctx.input(|i| i.max_texture_side).max(512) as u32;
                    // A full-size texture also has to fit the resident byte
                    // budget, or one panorama evicts everything and thrashes.
                    let cap = match request.kind {
                        Kind::Full => max_side.min(MAX_FULL_TEXTURE_SIDE),
                        _ => max_side,
                    };
                    let upload = decoded.scaled(cap, cap);
                    let image = if upload.premultiplied {
                        egui::ColorImage::from_rgba_premultiplied(
                            [upload.width as usize, upload.height as usize],
                            &upload.rgba,
                        )
                    } else {
                        egui::ColorImage::from_rgba_unmultiplied(
                            [upload.width as usize, upload.height as usize],
                            &upload.rgba,
                        )
                    };
                    let name = format!(
                        "{:?}:{}",
                        request.kind,
                        request
                            .path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("")
                    );
                    // Request mipmaps so a large texture drawn minified
                    // (fit-to-window) is filtered smoothly instead of
                    // aliasing. The egui-wgpu backend ignores
                    // `mipmap_mode` today; the flag is honoured by
                    // egui_glow and costs nothing to request.
                    let options = TextureOptions::LINEAR
                        .with_mipmap_mode(Some(egui::TextureFilter::Linear));
                    let texture = ctx.load_texture(name, image, options);
                    Some((texture, upload.width, upload.height, width, height))
                }
                Err(error) => {
                    log::warn!("{}: {error}", request.path.display());
                    match request.kind {
                        Kind::Full => {
                            self.failed_fulls.insert(request.path.clone());
                        }
                        Kind::Thumb | Kind::Preview => {
                            self.failed_thumbs
                                .insert((request.path.clone(), request.size));
                        }
                    }
                    None
                }
            };
            let Some((texture, tex_w, tex_h, width, height)) = built else {
                continue;
            };
            match request.kind {
                Kind::Thumb | Kind::Preview => {
                    let key = (request.path.clone(), request.size);
                    if let Some(old) = self.thumbs.remove(&key) {
                        self.thumb_bytes -= rgba_bytes(old.width, old.height);
                        if let Some(at) = self.thumbs_order.iter().position(|k| *k == key) {
                            self.thumbs_order.remove(at);
                        }
                    }
                    self.thumb_bytes += rgba_bytes(tex_w, tex_h);
                    self.thumb_best
                        .entry(request.path.clone())
                        .and_modify(|best| *best = (*best).max(request.size))
                        .or_insert(request.size);
                    self.thumbs_order.push_back(key.clone());
                    self.thumbs.insert(
                        key,
                        ThumbEntry {
                            texture,
                            width,
                            height,
                        },
                    );
                }
                Kind::Full => {
                    let key = request.path.clone();
                    // 背景工作可能亂序完成；較低解析度的結果不可覆蓋已載入的較清晰 texture。
                    if self
                        .fulls
                        .get(&key)
                        .is_some_and(|old| old.texture_side > tex_w.max(tex_h))
                    {
                        continue;
                    }
                    self.failed_fulls.remove(&key);
                    if let Some(old) = self.fulls.remove(&key) {
                        self.full_bytes -= old.bytes;
                        if let Some(at) = self.fulls_order.iter().position(|k| *k == key) {
                            self.fulls_order.remove(at);
                        }
                    }
                    let bytes = rgba_bytes(tex_w, tex_h);
                    self.full_bytes += bytes;
                    self.fulls_order.push_back(key.clone());
                    self.fulls.insert(
                        key,
                        FullEntry {
                            texture,
                            width,
                            height,
                            bytes,
                            texture_side: tex_w.max(tex_h),
                        },
                    );
                }
            }
        }
        self.trim(protect);
        arrived
    }

    fn trim(&mut self, protect: Option<&Path>) {
        while self.thumbs_order.len() > MAX_THUMBS || self.thumb_bytes > MAX_THUMB_BYTES {
            let Some(key) = self.thumbs_order.pop_front() else {
                break;
            };
            if let Some(old) = self.thumbs.remove(&key) {
                self.thumb_bytes -= rgba_bytes(old.width, old.height);
                // Recompute the best size only when the evicted entry was
                // the largest one for its path.
                if self.thumb_best.get(&key.0) == Some(&key.1) {
                    let best = self
                        .thumbs
                        .keys()
                        .filter(|(p, _)| p == &key.0)
                        .map(|(_, size)| *size)
                        .max();
                    match best {
                        Some(size) => {
                            self.thumb_best.insert(key.0.clone(), size);
                        }
                        None => {
                            self.thumb_best.remove(&key.0);
                        }
                    }
                }
            }
        }
        // The displayed picture goes to the back of the LRU *before* eviction:
        // arrivals queued behind it must be the ones that fall out.
        if let Some(path) = protect {
            if let Some(at) = self.fulls_order.iter().position(|k| k == path) {
                let key = self.fulls_order.remove(at).expect("position found");
                self.fulls_order.push_back(key);
            }
        }
        while self.fulls_order.len() > 1
            && (self.fulls_order.len() > MAX_FULLS || self.full_bytes > MAX_FULL_BYTES)
        {
            let Some(key) = self.fulls_order.pop_front() else {
                break;
            };
            if let Some(old) = self.fulls.remove(&key) {
                self.full_bytes -= old.bytes;
            }
        }
    }

    pub fn clear_thumbs(&mut self) {
        self.thumbs.clear();
        self.thumbs_order.clear();
        self.thumb_best.clear();
        self.thumb_bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumb_cache_evicts_to_stay_within_budget() {
        let ctx = egui::Context::default();
        let mut caches = Caches::default();
        let image = egui::ColorImage::filled([1000, 1000], egui::Color32::WHITE);

        for index in 0..60 {
            let texture =
                ctx.load_texture(format!("thumb{index}"), image.clone(), Default::default());
            let key = (
                PathBuf::from(format!("/tmp/lumiere_budget_{index}.png")),
                100,
            );
            caches.thumb_bytes += rgba_bytes(1000, 1000);
            caches.thumbs_order.push_back(key.clone());
            caches.thumbs.insert(
                key,
                ThumbEntry {
                    texture,
                    width: 1000,
                    height: 1000,
                },
            );
        }
        caches.trim(None);

        let expected = MAX_THUMB_BYTES / rgba_bytes(1000, 1000);
        assert_eq!(caches.thumbs.len(), expected);
        assert_eq!(caches.thumbs_order.len(), expected);
        assert!(caches.thumb_bytes <= MAX_THUMB_BYTES);
        assert!(caches
            .thumbs
            .contains_key(&(PathBuf::from("/tmp/lumiere_budget_59.png"), 100)));
    }
}
