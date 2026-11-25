//! 實驗性 3D 模型檢視器：`gltf` 解析 .glb、wgpu 離屏渲染。
//!
//! 架構照 [`crate::video`]：背景 thread 擁有 wgpu instance/device（不 Send
//! 到 UI thread），解析幾何與 baseColor 貼圖、上傳 GPU、建立管線，然後
//! 阻塞等待渲染指令；UI thread 持有 camera 狀態與 texture，orbit/zoom 時
//! 把最新 camera 送過去、只渲染最新一幀（不跑 60fps 迴圈）。
//!
//! 離屏渲染與 readback 路徑已於 Phase 0 spike 在 Metal / D3D12 / Vulkan
//! 三平台驗證（spike 代碼已從 repo 移除）。wgpu 27 關鍵限制：
//! - uniform 走 bind group（Metal 無 PUSH_CONSTANT capability）。
//! - readback：先 submit copy（staging 必須 Idle）、poll、再 map/read/unmap。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use eframe::egui::{self, ColorImage, Context, TextureHandle, TextureOptions, Ui, Vec2};
use glam::Vec3;
use wgpu::util::DeviceExt;
use wgpu::{Backends, PollType};

use crate::app::App;

/// 離屏渲染的內部解析度；texture 在 UI 端縮放填滿畫布。
const WIDTH: u32 = 1024;
const HEIGHT: u32 = 1024;
/// 渲染背景色（3D viewport 慣用深色）。
const BG: [f32; 4] = [24.0 / 255.0, 26.0 / 255.0, 32.0 / 255.0, 1.0];

/// 資源保護上限（spike 規劃）：防止超大模型拖垮記憶體 / GPU。
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024; // 64 MiB
const MAX_TOTAL_VERTICES: usize = 5_000_000;
const MAX_TEXTURE_DIM: u32 = 8192;
/// WASD 鍵盤 orbit 角速度（rad/s）。
const KEY_ORBIT_SPEED: f32 = 1.2;
/// 相機 fit 距離的 margin：fit_dist = radius / tan(fov/2) * FIT_MARGIN。
/// 邊界球 fit 對任意視角都保證不裁切（最壞情況 = 對角直視），1.1 留 10%
/// 餘裕；舊值 1.35 讓高瘦模型（如門）在畫面只佔七成。
const FIT_MARGIN: f32 = 1.1;

/// 相機軌道參數（球座標，围绕模型中心）。
#[derive(Clone, Copy, PartialEq, Debug)]
struct Camera {
    yaw: f32,
    pitch: f32,
    /// 距離 = fit_dist * zoom；zoom 1.0 = 剛好框住模型。
    zoom: f32,
}

/// 視角切換（gizmo 點軸 / 雙擊 reset）的補間動畫；easeInOutCubic。
const ANIM_SECS: f32 = 0.55;

#[derive(Clone, Copy)]
struct CameraAnim {
    from: Camera,
    to: Camera,
    start: Instant,
}

impl CameraAnim {
    /// 目前應顯示的 camera；`== to` 時動畫結束。
    fn advance(&self, now: Instant) -> Camera {
        let t = (now.duration_since(self.start).as_secs_f32() / ANIM_SECS).min(1.0);
        let e = if t < 0.5 {
            4.0 * t * t * t
        } else {
            1.0 - (-2.0 * t + 2.0).powf(3.0) / 2.0
        };
        Camera {
            yaw: self.from.yaw + (self.to.yaw - self.from.yaw) * e,
            pitch: self.from.pitch + (self.to.pitch - self.from.pitch) * e,
            zoom: self.from.zoom + (self.to.zoom - self.from.zoom) * e,
        }
    }
}

impl Default for Camera {
    fn default() -> Self {
        Self::new()
    }
}

impl Camera {
    fn new() -> Self {
        // 產品檢視慣用的 3/4 視角（yaw 45°、約 23° 俯角）：正面直視會把
        // 模型看成 2D 剪影，3/4 角才能看出立體結構。
        Self {
            yaw: std::f32::consts::FRAC_PI_4,
            pitch: 0.4,
            zoom: 1.0,
        }
    }

    /// 球座標 → 由中心指向相機的單位方向。
    fn direction(&self) -> Vec3 {
        Vec3::new(
            self.pitch.cos() * self.yaw.sin(),
            self.pitch.sin(),
            self.pitch.cos() * self.yaw.cos(),
        )
    }
}

enum Command {
    /// 以指定 camera 渲染一幀；`wireframe` 決定用 solid 還是 wireframe 管線。
    Render(Camera, bool),
}

enum Event {
    Meta {
        primitives: usize,
        vertices: usize,
    },
    Frame {
        width: usize,
        height: usize,
        pixels: Vec<u8>,
    },
    Error(String),
}

#[derive(Default)]
pub struct ModelPlayer {
    path: Option<PathBuf>,
    cancel: Option<Arc<AtomicBool>>,
    commands: Option<mpsc::Sender<Command>>,
    events: Option<mpsc::Receiver<Event>>,
    texture: Option<TextureHandle>,
    size: [usize; 2],
    error: Option<String>,
    meta: Option<(usize, usize)>,
    camera: Camera,
    /// 視角切換補間動畫（gizmo / 雙擊）；None = 無動畫。
    anim: Option<CameraAnim>,
    /// wireframe 顯示開關（UI 端狀態，隨 render 指令送 background thread）。
    wireframe: bool,
    /// 自動旋轉（連續 orbit）開關。
    auto_rotate: bool,
}

impl Drop for ModelPlayer {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl ModelPlayer {
    pub fn clear(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        *self = Self::default();
    }

    pub fn is_ready(&self) -> bool {
        self.texture.is_some()
    }

    pub fn meta(&self) -> Option<(usize, usize)> {
        self.meta
    }

    fn open(&mut self, path: &Path, ctx: &Context) {
        if self.path.as_deref() == Some(path) && self.cancel.is_some() {
            return;
        }
        self.clear();
        self.path = Some(path.to_owned());
        self.camera = Camera::new();
        let (command_tx, command_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(Arc::clone(&cancel));
        self.commands = Some(command_tx);
        self.events = Some(event_rx);
        let path = path.to_owned();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("lumiere-model-gpu".into())
            .spawn(move || {
                let result = run(&path, &ctx, &cancel, &command_rx, &event_tx);
                if let Err(error) = result {
                    let _ = event_tx.send(Event::Error(error));
                    ctx.request_repaint();
                }
            })
            .ok();
        // 首幀由 UI 端送；thread 完成場景建立前指令會在 channel 緩衝。
        self.request_render(self.camera);
    }

    /// 視角切到 (yaw, pitch)（zoom 回到 fit）：起補間動畫、yaw 走最短路徑。
    /// 每幀由 UI 端 [`ModelPlayer` 呼叫方] 推進 `anim`。
    pub fn animate_to(&mut self, yaw: f32, pitch: f32) {
        let from = self.camera;
        let mut dyaw = (yaw - from.yaw) % std::f32::consts::TAU;
        if dyaw > std::f32::consts::PI {
            dyaw -= std::f32::consts::TAU;
        }
        if dyaw < -std::f32::consts::PI {
            dyaw += std::f32::consts::TAU;
        }
        self.anim = Some(CameraAnim {
            from,
            to: Camera {
                yaw: from.yaw + dyaw,
                pitch,
                zoom: 1.0,
            },
            start: Instant::now(),
        });
    }

    /// 取消進行中的視角動畫（滑鼠/鍵盤手動操作時）。
    pub fn stop_anim(&mut self) {
        self.anim = None;
    }

    /// 收 background thread 的事件，更新 texture。
    fn pump(&mut self, ctx: &Context) {
        let Some(events) = &self.events else {
            return;
        };
        while let Ok(event) = events.try_recv() {
            match event {
                Event::Meta {
                    primitives,
                    vertices,
                } => {
                    self.meta = Some((primitives, vertices));
                }
                Event::Frame {
                    width,
                    height,
                    pixels,
                } => {
                    self.size = [width, height];
                    let image = ColorImage::from_rgba_unmultiplied(self.size, &pixels);
                    if let Some(texture) = &mut self.texture {
                        texture.set(image, TextureOptions::LINEAR);
                    } else {
                        self.texture =
                            Some(ctx.load_texture("model", image, TextureOptions::LINEAR));
                    }
                    ctx.request_repaint();
                }
                Event::Error(error) => {
                    self.error = Some(error);
                    ctx.request_repaint();
                }
            }
        }
    }

    /// 送出渲染指令；只渲染最新 camera（drain 舊指令）。
    fn request_render(&mut self, camera: Camera) {
        self.camera = camera;
        if let Some(commands) = &self.commands {
            let _ = commands.send(Command::Render(camera, self.wireframe));
        }
    }

    /// 切換 wireframe / auto-rotate 後重新渲染當前視角。
    fn apply_view_flags(&mut self) {
        self.request_render(self.camera);
    }
}

/// 背景 thread 擁有的 GPU 場景：device、幾何、管線、離屏 target。
struct Scene {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    /// wireframe 管線（同 shader，polygon_mode = Wireframe、不 cull）。
    wire_pipeline: wgpu::RenderPipeline,
    uniform_buf: wgpu::Buffer,
    primitives: Vec<Primitive>,
    /// MSAA 4x 離屏 target（render 後 resolve 到 `resolve_target`）。
    /// 保留 Texture 使 msaa_view 有效；讀取走 resolve 結果。
    #[allow(dead_code)]
    msaa_target: wgpu::Texture,
    msaa_view: wgpu::TextureView,
    /// 非 MSAA 的 resolve 結果；readback 複製來源（邊長是 64 的倍數）。
    resolve_target: wgpu::Texture,
    resolve_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    staging: wgpu::Buffer,
    /// 離屏 target 的邊長（方型 size x size）。
    size: u32,
    center: Vec3,
    /// grid 地板的 LineList primitive（Option：build 時建立）。
    grid: Option<Primitive>,
    /// grid 用 blending 管線。
    grid_pipeline: wgpu::RenderPipeline,
    fov: f32,
    near: f32,
    far: f32,
    /// IBL 環境圖（equirect HDR，binding 5/6 由所有 bind group 共享）。
    /// 保留資源使 bind group 有效；render 後不再讀取。
    #[allow(dead_code)]
    env: wgpu::Texture,
    #[allow(dead_code)]
    env_view: wgpu::TextureView,
    #[allow(dead_code)]
    env_sampler: wgpu::Sampler,
}

struct Primitive {
    vbuf: wgpu::Buffer,
    ibuf: wgpu::Buffer,
    index_count: u32,
    index_format: wgpu::IndexFormat,
    bind_group: wgpu::BindGroup,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Zeroable, bytemuck::Pod)]
struct Vertex {
    pos: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
}

struct GpuPrimitive {
    verts: Vec<Vertex>,
    index_data: Vec<u32>,
    index_format: wgpu::IndexFormat,
    albedo: Option<(Vec<u8>, [u32; 2])>,
    /// material 的 baseColorFactor（glTF linear 空間）；無則白。
    base_color: [f32; 4],
    /// PBR metallic / roughness 因子（IBL specular 用）。
    metallic: f32,
    roughness: f32,
}

/// 拒絕 loader 不解碼的幾何壓縮 extension。gltf crate 不解碼 Draco/meshopt，
/// 壓縮 payload 保留原樣；若直接讀取壓縮 accessor 會因 bufferView 過小而
/// 回 None / 吐錯位資料。在讀取前偵測並回明確、可操作的錯誤。
fn check_compression_extensions(document: &gltf::Document) -> Result<(), String> {
    for mesh in document.meshes() {
        for primitive in mesh.primitives() {
            if let Some(exts) = primitive.extensions() {
                if exts.contains_key("KHR_draco_mesh_compression") {
                    return Err(
                        "Draco-compressed geometry (KHR_draco_mesh_compression) is not supported"
                            .to_string(),
                    );
                }
            }
        }
    }
    for accessor in document.accessors() {
        if let Some(exts) = accessor.extensions() {
            if exts.contains_key("EXT_meshopt_compression") {
                return Err(
                    "meshopt-compressed geometry (EXT_meshopt_compression) is not supported"
                        .to_string(),
                );
            }
        }
        if let Some(view) = accessor.view() {
            if let Some(exts) = view.extensions() {
                if exts.contains_key("EXT_meshopt_compression") {
                    return Err(
                        "meshopt-compressed geometry (EXT_meshopt_compression) is not supported"
                            .to_string(),
                    );
                }
            }
        }
    }
    Ok(())
}

/// 解析 .glb bytes → GPU-ready primitives + 邊界球資訊。
///
/// 與 GPU / thread 無關，可 headless 測試。回傳 `(primitives, center,
/// radius, total_vertices, bottom)`；bottom 是邊界盒底端（grid 平面高度）。
fn parse_glb(bytes: &[u8]) -> Result<(Vec<GpuPrimitive>, Vec3, f32, usize, Vec3), String> {
    let (document, buffers, images) =
        gltf::import_slice(bytes).map_err(|e| format!("gltf import failed: {e}"))?;

    // 攔截尚不支援的幾何壓縮 extension。gltf crate 不解碼 Draco/meshopt，
    // 若直接讀取壓縮 accessor 會因 bufferView 過小而回 None / 吐錯位資料；
    // 在讀取前偵測並給出明確、可操作的錯誤。
    check_compression_extensions(&document)?;

    let mut gpus: Vec<GpuPrimitive> = Vec::new();
    let mut total_vertices = 0usize;
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];

    'meshes: for mesh in document.meshes() {
        for primitive in mesh.primitives() {
            if primitive.mode() != gltf::mesh::Mode::Triangles {
                continue;
            }
            let get_buf = |b: gltf::Buffer| buffers.get(b.index()).map(|d| &d.0[..]);
            let reader = primitive.reader(get_buf);
            let positions = reader
                .read_positions()
                .ok_or("primitive has no positions")?
                .collect::<Vec<_>>();
            if positions.is_empty() {
                continue;
            }
            total_vertices += positions.len();
            if total_vertices > MAX_TOTAL_VERTICES {
                return Err(format!(
                    "model too complex ({} vertices, limit {})",
                    total_vertices, MAX_TOTAL_VERTICES
                ));
            }
            let indices = reader.read_indices().map(|ri| match ri {
                gltf::mesh::util::ReadIndices::U8(i) => i.map(|x| x as u32).collect::<Vec<u32>>(),
                gltf::mesh::util::ReadIndices::U16(i) => i.map(|x| x as u32).collect::<Vec<u32>>(),
                gltf::mesh::util::ReadIndices::U32(i) => i.collect::<Vec<u32>>(),
            });
            let normals = reader
                .read_normals()
                .map(|r| r.collect::<Vec<_>>())
                .unwrap_or_else(|| vec![[0.0, 0.0, 1.0]; positions.len()]);
            let uvs = match reader.read_tex_coords(0) {
                Some(gltf::mesh::util::ReadTexCoords::U8(i)) => i
                    .map(|[x, y]| [x as f32 / 255.0, y as f32 / 255.0])
                    .collect(),
                Some(gltf::mesh::util::ReadTexCoords::U16(i)) => i
                    .map(|[x, y]| [x as f32 / 65535.0, y as f32 / 65535.0])
                    .collect(),
                Some(gltf::mesh::util::ReadTexCoords::F32(i)) => i.collect(),
                None => vec![[0.5, 0.5]; positions.len()],
            };

            // 累加邊界盒（相機 fit 用）。
            for p in &positions {
                for k in 0..3 {
                    min[k] = min[k].min(p[k]);
                    max[k] = max[k].max(p[k]);
                }
            }

            // baseColor 貼圖與 PBR 因子。
            let mut albedo: Option<(Vec<u8>, [u32; 2])> = None;
            let material = primitive.material();
            let pbr = material.pbr_metallic_roughness();
            // baseColorFactor（linear）；無則預設白 [1,1,1,1]。
            let base_color = pbr.base_color_factor();
            let metallic = pbr.metallic_factor();
            let roughness = pbr.roughness_factor();
            if let Some(tex) = pbr.base_color_texture() {
                if let Some(gimg) = images.get(tex.texture().source().index()) {
                    albedo = Some(rgba_from_gltf_image(gimg));
                }
            }
            if let Some((_, [w, h])) = &albedo {
                if *w > MAX_TEXTURE_DIM || *h > MAX_TEXTURE_DIM {
                    return Err(format!(
                        "texture too large ({w}x{h}, limit {MAX_TEXTURE_DIM})",
                    ));
                }
            }

            let verts: Vec<Vertex> = positions
                .iter()
                .zip(normals.iter().zip(uvs.iter()))
                .map(|(p, (n, uv))| Vertex {
                    pos: *p,
                    normal: *n,
                    uv: *uv,
                })
                .collect();
            let (index_data, index_format) = match indices {
                Some(idx) => (idx, wgpu::IndexFormat::Uint32),
                None => (
                    (0..positions.len() as u32).collect::<Vec<u32>>(),
                    wgpu::IndexFormat::Uint32,
                ),
            };
            gpus.push(GpuPrimitive {
                verts,
                index_data,
                index_format,
                albedo,
                base_color,
                metallic,
                roughness,
            });
            if gpus.len() >= 64 {
                break 'meshes;
            }
        }
    }

    if gpus.is_empty() {
        return Err("no triangle primitives found".into());
    }

    // 邊界球（邊界盒中心 + 最遠頂點距離）。
    let center = Vec3::new(
        (min[0] + max[0]) / 2.0,
        (min[1] + max[1]) / 2.0,
        (min[2] + max[2]) / 2.0,
    );
    let mut radius = 0.0f32;
    for gp in &gpus {
        for v in &gp.verts {
            radius = radius.max((Vec3::from(v.pos) - center).length());
        }
    }
    if radius <= 0.0 {
        radius = 1.0;
    }

    Ok((
        gpus,
        center,
        radius,
        total_vertices,
        Vec3::new(min[0], min[1], min[2]),
    ))
}

fn run(
    path: &Path,
    ctx: &Context,
    cancel: &AtomicBool,
    commands: &mpsc::Receiver<Command>,
    events: &mpsc::Sender<Event>,
) -> Result<(), String> {
    // 資源保護：先查檔案大小（解析前）。
    let file_len = std::fs::metadata(path)
        .map_err(|e| format!("cannot read model: {e}"))?
        .len();
    if file_len > MAX_FILE_BYTES {
        return Err(format!(
            "model too large ({} bytes, limit {} bytes)",
            file_len, MAX_FILE_BYTES
        ));
    }

    // async 部分（instance/adapter/device）用 pollster 阻塞等待。instance
    // 保持存活到 run 結束（device 已獨立，但保留較安全）。
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: Backends::all(),
        ..Default::default()
    });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .map_err(|e| format!("no GPU adapter: {e}"))?;
    let (device, queue) = request_model_device(&adapter)?;

    if cancel.load(Ordering::Relaxed) {
        return Ok(());
    }

    let bytes = std::fs::read(path).map_err(|e| format!("cannot read model: {e}"))?;
    let (gpus, center, radius, total_vertices, bottom) = parse_glb(&bytes)?;

    let fov = 45.0f32.to_radians();
    let near = (radius * 0.01).max(0.001);
    let far = radius * 10.0;

    let scene = Scene::build(
        &device, &queue, &gpus, center, bottom, radius, fov, near, far, WIDTH,
    )
    .map_err(|e| format!("GPU setup failed: {e}"))?;

    let _ = events.send(Event::Meta {
        primitives: gpus.len(),
        vertices: total_vertices,
    });

    // ---- 渲染迴圈：阻塞等 camera，drain 到最新，只渲染最新一幀 -----------
    // （光源在 render 內固定於世界座標，不需由外部傳入。）
    let mut scene = scene;
    let fit_dist = radius / (fov * 0.5).tan() * FIT_MARGIN;
    loop {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        // 阻塞等第一筆指令；channel 關閉（UI 端 drop）則結束。
        let first = match commands.recv() {
            Ok(c) => c,
            Err(_) => break,
        };
        let mut latest = first;
        while let Ok(c) = commands.try_recv() {
            latest = c;
        }
        let Command::Render(Camera { yaw, pitch, zoom }, wireframe) = latest;
        let dist = fit_dist * zoom;
        match scene.render(yaw, pitch, dist, wireframe) {
            Ok(pixels) => {
                let _ = events.send(Event::Frame {
                    width: WIDTH as usize,
                    height: HEIGHT as usize,
                    pixels,
                });
                ctx.request_repaint();
            }
            Err(e) => {
                let _ = events.send(Event::Error(e));
                break;
            }
        }
    }
    Ok(())
}

/// pipeline 變體（共用同一 shader，只差幾何/寫入方式）：
/// solid（Fill、寫 depth）/ wireframe（Line）/ grid（LineList、blend、不寫 depth）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum PipelineKind {
    Solid,
    Wire,
    Grid,
}

impl PipelineKind {
    fn polygon(self) -> wgpu::PolygonMode {
        match self {
            PipelineKind::Solid => wgpu::PolygonMode::Fill,
            PipelineKind::Wire | PipelineKind::Grid => wgpu::PolygonMode::Line,
        }
    }
    fn topology(self) -> wgpu::PrimitiveTopology {
        match self {
            PipelineKind::Grid => wgpu::PrimitiveTopology::LineList,
            _ => wgpu::PrimitiveTopology::TriangleList,
        }
    }
    /// 畫完模型後 grid 用 blend 疊上；其餘直接寫入。
    const fn depth_write(self) -> bool {
        !matches!(self, PipelineKind::Grid)
    }
}

/// 建立 render pipeline（`kind` 決定 topology、culling、depth write、blend）。
fn create_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    label: &str,
    kind: PipelineKind,
) -> wgpu::RenderPipeline {
    // grid 線條用 src-alpha blend 疊在模型/背景上（alpha 恒為 1，效果等同 src-over）。
    let blend = kind == PipelineKind::Grid;
    let blend_state = wgpu::BlendState::ALPHA_BLENDING;
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<Vertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![
                    0 => Float32x3,
                    1 => Float32x3,
                    2 => Float32x2
                ],
            }],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba8Unorm,
                // grid 線條用 src-alpha blend 疊在模型/背景上（alpha 恒為 1，
                // 效果等同 src-over）。
                blend: if blend { Some(blend_state) } else { None },
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: kind.topology(),
            cull_mode: if kind.polygon() == wgpu::PolygonMode::Line {
                None
            } else {
                Some(wgpu::Face::Back)
            },
            front_face: wgpu::FrontFace::Ccw,
            polygon_mode: kind.polygon(),
            ..Default::default()
        },
        // 離屏 target 是 MSAA 4x；管線的 sample_count 必須與 render pass 一致
        // （wgpu 驗證）。
        multisample: wgpu::MultisampleState {
            count: 4,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: kind.depth_write(),
            depth_compare: wgpu::CompareFunction::Less,
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multiview: None,
        cache: None,
    })
}

/// Request a device with the optional `POLYGON_MODE_LINE` feature enabled when
/// the adapter supports it (needed by the wireframe pipeline). Adapters
/// without line mode still get a device; the wire pipeline then falls back to
/// solid in `Scene::build`.
fn request_model_device(adapter: &wgpu::Adapter) -> Result<(wgpu::Device, wgpu::Queue), String> {
    let mut required = wgpu::Features::empty();
    if adapter
        .features()
        .contains(wgpu::Features::POLYGON_MODE_LINE)
    {
        required |= wgpu::Features::POLYGON_MODE_LINE;
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: required,
        ..Default::default()
    }))
    .map_err(|e| format!("request_device failed: {e}"))?;
    Ok((device, queue))
}

impl Scene {
    #[allow(clippy::too_many_arguments)]
    fn build(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        gpus: &[GpuPrimitive],
        center: Vec3,
        bottom: Vec3,
        radius: f32,
        fov: f32,
        near: f32,
        far: f32,
        size: u32,
    ) -> Result<Self, String> {
        // Normalize the offscreen size to a multiple of 64 so that `size * 4`
        // is always a multiple of 256 (COPY_BYTES_PER_ROW_ALIGNMENT) for the
        // readback. Callers (viewer: 1024, thumbnail service: any size) pass a
        // logical size; the GPU target is rounded up to the nearest 64.
        let size = size.max(64).div_ceil(64) * 64;
        // ---- shared pipeline resources ------------------------------------
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let (env, env_view) = build_environment(device, queue);
        let env_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("env-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,

            ..Default::default()
        });
        let bg_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bg-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // 每 primitive 的 metallic / roughness（vec2）。
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // 共享的 IBL 環境圖（sampler + equirect HDR texture）。
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("shader"),
            source: wgpu::ShaderSource::Wgsl(CODE.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[&bg_layout],
            push_constant_ranges: &[],
        });
        let pipeline = create_pipeline(
            device,
            &shader,
            &pipeline_layout,
            "pipeline",
            PipelineKind::Solid,
        );
        // wireframe 需要 POLYGON_MODE_LINE feature；adapter 不支援時 fallback 到
        // solid 管線（wireframe 開關只是不生效，不 crash）。
        let wire_pipeline = if device
            .features()
            .contains(wgpu::Features::POLYGON_MODE_LINE)
        {
            create_pipeline(
                device,
                &shader,
                &pipeline_layout,
                "wire",
                PipelineKind::Wire,
            )
        } else {
            pipeline.clone()
        };
        // grid 地板：LineList + blend + 不寫 depth（模型畫完後疊上）。
        // 同樣需要 POLYGON_MODE_LINE；不支援時沒有 grid（fallback 無效）。
        let grid_pipeline = if device
            .features()
            .contains(wgpu::Features::POLYGON_MODE_LINE)
        {
            create_pipeline(
                device,
                &shader,
                &pipeline_layout,
                "grid",
                PipelineKind::Grid,
            )
        } else {
            wire_pipeline.clone()
        };

        // 單一 uniform buffer，所有 primitive 共用；每次 render 更新。
        // 布局：mvp(16) + key(3) + fill(3) = 22 float，16-byte 對齊到 24。
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("uniforms"),
            size: std::mem::size_of::<[f32; 24]>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // ---- per-primitive buffers + bind groups --------------------------
        let mut primitives = Vec::with_capacity(gpus.len());
        for gp in gpus {
            let vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("vertices"),
                contents: bytemuck::cast_slice(&gp.verts),
                usage: wgpu::BufferUsages::VERTEX,
            });
            let ibuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("indices"),
                contents: bytemuck::cast_slice(&gp.index_data),
                usage: wgpu::BufferUsages::INDEX,
            });
            let (albedo_view, _albedo_tex) = upload_albedo(device, queue, &gp.albedo);
            // 每 primitive 的 baseColorFactor uniform（16 bytes，build 時寫一次）。
            let base_color_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("base_color"),
                contents: bytemuck::cast_slice(&gp.base_color),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            // metallic / roughness（vec2，16-byte 對齊）。
            let metal_rough = [gp.metallic, gp.roughness];
            let metal_rough_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("metal_rough"),
                contents: bytemuck::cast_slice(&metal_rough),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg"),
                layout: &bg_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Sampler(&sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&albedo_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &uniform_buf,
                            offset: 0,
                            size: None,
                        }),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &base_color_buf,
                            offset: 0,
                            size: None,
                        }),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &metal_rough_buf,
                            offset: 0,
                            size: None,
                        }),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::Sampler(&env_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: wgpu::BindingResource::TextureView(&env_view),
                    },
                ],
            });
            primitives.push(Primitive {
                vbuf,
                ibuf,
                index_count: gp.index_data.len() as u32,
                index_format: gp.index_format,
                bind_group,
            });
        }

        // ---- grid 地板（LineList）：模型底端高度、9×9 線、間距 radius/4 ----
        // 每格線用 IBL shader 上色（暗藍灰 base_color、normal +Y），所以會隨
        // 環境光微亮；blend 疊在模型之下。spacing 為 0 時跳過（退化模型）。
        let mut grid = None;
        let spacing = radius * 0.25;
        if spacing > 0.0 {
            let cy = bottom.y;
            let mut verts: Vec<Vertex> = Vec::new();
            let extent = 4.0 * radius;
            for i in -4..=4 {
                let off = i as f32 * spacing;
                // X 方向的線（固定 z、沿 X 軸）。
                verts.push(Vertex {
                    pos: [center.x - extent, cy, center.z + off],
                    normal: [0.0, 1.0, 0.0],
                    uv: [0.0, 0.0],
                });
                verts.push(Vertex {
                    pos: [center.x + extent, cy, center.z + off],
                    normal: [0.0, 1.0, 0.0],
                    uv: [0.0, 0.0],
                });
                // Z 方向的線（固定 x、沿 Z 軸）。
                verts.push(Vertex {
                    pos: [center.x + off, cy, center.z - extent],
                    normal: [0.0, 1.0, 0.0],
                    uv: [0.0, 0.0],
                });
                verts.push(Vertex {
                    pos: [center.x + off, cy, center.z + extent],
                    normal: [0.0, 1.0, 0.0],
                    uv: [0.0, 0.0],
                });
            }
            let vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("grid-vertices"),
                contents: bytemuck::cast_slice(&verts),
                usage: wgpu::BufferUsages::VERTEX,
            });
            // 暗藍灰線條；IBL 對 +Y 法線有天花板光，base 要低才不會刺眼。
            let grid_base_color = [0.03f32, 0.033, 0.045, 1.0];
            let base_color_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("grid-base-color"),
                contents: bytemuck::cast_slice(&grid_base_color),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let metal_rough = [0.0f32, 1.0];
            let metal_rough_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("grid-metal-rough"),
                contents: bytemuck::cast_slice(&metal_rough),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let (white_view, _white_tex) = upload_albedo(device, queue, &None);
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("grid-bg"),
                layout: &bg_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Sampler(&sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&white_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &uniform_buf,
                            offset: 0,
                            size: None,
                        }),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &base_color_buf,
                            offset: 0,
                            size: None,
                        }),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &metal_rough_buf,
                            offset: 0,
                            size: None,
                        }),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::Sampler(&env_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: wgpu::BindingResource::TextureView(&env_view),
                    },
                ],
            });
            grid = Some(Primitive {
                vbuf,
                ibuf: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("grid-indices"),
                    size: 4,
                    usage: wgpu::BufferUsages::INDEX,
                    mapped_at_creation: false,
                }),
                index_count: 0,
                index_format: wgpu::IndexFormat::Uint32,
                bind_group,
            });
        }
        // MSAA 在離屏 target 做抗鋸齒（4x），render pass resolve 到單採樣
        // `resolve_target`，readback 複製 resolve 結果（MSAA texture 不能
        // 直接 copy_texture_to_buffer）。
        let msaa_target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen-msaa"),
            size: wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 4,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let msaa_view = msaa_target.create_view(&wgpu::TextureViewDescriptor::default());
        let resolve_target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen-resolve"),
            size: wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let resolve_view = resolve_target.create_view(&wgpu::TextureViewDescriptor::default());
        let depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("depth"),
            size: wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 4,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());
        let byte_len = (size * size * 4) as wgpu::BufferAddress;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("staging"),
            size: byte_len,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        Ok(Self {
            device: device.clone(),
            queue: queue.clone(),
            pipeline,
            wire_pipeline,
            uniform_buf,
            primitives,
            msaa_target,
            msaa_view,
            resolve_target,
            resolve_view,
            depth_view,
            staging,
            size,
            center,
            fov,
            near,
            far,
            grid,
            grid_pipeline,
            env,
            env_view,
            env_sampler,
        })
    }

    /// The normalized (multiple-of-64) offscreen size this scene renders at.
    fn size(&self) -> u32 {
        self.size
    }

    fn render(
        &mut self,
        yaw: f32,
        pitch: f32,
        dist: f32,
        wireframe: bool,
    ) -> Result<Vec<u8>, String> {
        let dir = Vec3::new(
            pitch.cos() * yaw.sin(),
            pitch.sin(),
            pitch.cos() * yaw.cos(),
        );
        let cam = self.center + dir * dist;
        let proj = glam::camera::rh::proj::directx::perspective(self.fov, 1.0, self.near, self.far);
        let view = glam::camera::rh::view::look_at_mat4(cam, self.center, Vec3::Y);
        let mvp = proj * view;
        // IBL 照明的相機世界座標（shader 用 cam_pos - world 算視方向）。
        let uniform: [f32; 24] = {
            let mut v: [f32; 24] = [0.0; 24];
            v[..16].copy_from_slice(&mvp.to_cols_array());
            v[16..19].copy_from_slice(&cam.to_array());
            v
        };
        self.queue
            .write_buffer(&self.uniform_buf, 0, bytemuck::cast_slice(&uniform));

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("render"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.msaa_view,
                    resolve_target: Some(&self.resolve_view),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: BG[0] as f64,
                            g: BG[1] as f64,
                            b: BG[2] as f64,
                            a: BG[3] as f64,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(if wireframe {
                &self.wire_pipeline
            } else {
                &self.pipeline
            });
            for prim in &self.primitives {
                pass.set_bind_group(0, &prim.bind_group, &[]);
                pass.set_vertex_buffer(0, prim.vbuf.slice(..));
                pass.set_index_buffer(prim.ibuf.slice(..), prim.index_format);
                pass.draw_indexed(0..prim.index_count, 0, 0..1);
            }
            // grid 地板：blend 管線、不寫 depth（模型已寫入 depth，會遮住線）。
            // wireframe 模式不畫 grid（線條會互相混）。
            if !wireframe {
                if let Some(grid) = &self.grid {
                    pass.set_pipeline(&self.grid_pipeline);
                    pass.set_bind_group(0, &grid.bind_group, &[]);
                    pass.set_vertex_buffer(0, grid.vbuf.slice(..));
                    pass.draw(0..36, 0..1);
                }
            }
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.resolve_target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    // `self.size` is a multiple of 64 (normalized in `build`),
                    // so `size * 4` is a multiple of 256, satisfying
                    // COPY_BYTES_PER_ROW_ALIGNMENT for the texture -> buffer
                    // readback.
                    bytes_per_row: Some(self.size * 4),
                    rows_per_image: None,
                },
            },
            wgpu::Extent3d {
                width: self.size,
                height: self.size,
                depth_or_array_layers: 1,
            },
        );
        let commands = encoder.finish();
        // copy 命令先提交（staging 必須 Idle），poll 完成後再 map/read/unmap。
        self.queue.submit([commands]);
        self.device
            .poll(PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .map_err(|e| format!("poll failed: {e}"))?;
        self.staging
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |_| {});
        self.device
            .poll(PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .map_err(|e| format!("poll failed: {e}"))?;
        let pixels = {
            let view = self.staging.slice(..).get_mapped_range();
            view.to_vec()
        };
        self.staging.unmap();
        Ok(pixels)
    }
}

/// gltf crate 1.4 已把 image 解成像素；統一轉 RGBA8。
fn rgba_from_gltf_image(gimg: &gltf::image::Data) -> (Vec<u8>, [u32; 2]) {
    let w = gimg.width;
    let h = gimg.height;
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    match gimg.format {
        gltf::image::Format::R8G8B8A8 => out.extend_from_slice(&gimg.pixels),
        gltf::image::Format::R8G8B8 => {
            for p in gimg.pixels.chunks(3) {
                out.extend_from_slice(p);
                out.push(255);
            }
        }
        gltf::image::Format::R8 => {
            for &r in &gimg.pixels {
                out.extend_from_slice(&[r, r, r, 255]);
            }
        }
        gltf::image::Format::R8G8 => {
            for p in gimg.pixels.chunks(2) {
                out.extend_from_slice(&[p[0], p[1], 0, 255]);
            }
        }
        // 16/32-bit 貼圖退回佔位白（乘上 baseColorFactor 後即為該色）。
        _ => {
            out = vec![255u8, 255, 255, 255];
            return (out, [1, 1]);
        }
    }
    (out, [w, h])
}

/// 程序化生成「室內影棚」equirect 環境圖（IBL 用）：暗色房間 + 三塊 softbox
/// （前上 key、左下 fill、後 rim）+ 地板反彈；HDR linear、256×128、9 層 mips
/// （wgpu 在 write_texture 後自動生成，mip 預過濾供 roughness 取樣）。
/// 顏色值刻意 > 1（softbox），讓金屬高光能超過 1 再由 ACES 拉回。
const ENV_W: u32 = 256;
const ENV_H: u32 = 128;

/// f32 → IEEE half（round-to-nearest-even）。
fn to_f16(x: f32) -> u16 {
    let bits = x.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    let mant = bits & 0x7FFFFF;
    if exp <= 0 {
        if exp < -10 {
            return sign; // 下溢 → ±0
        }
        let m = mant | 0x800000;
        let shift = 1 - exp as u32;
        let half = (m >> shift) as u16;
        let rem = m & ((1u32 << shift) - 1);
        let threshold = 1u32 << (shift - 1);
        // round-to-nearest-even
        let rounded = half + u16::from(rem > threshold || (rem == threshold && half & 1 != 0));
        return sign | rounded;
    }
    if exp >= 31 {
        return sign | 0x7C00; // 上溢 → ±Inf
    }
    let m10 = (mant >> 13) as u16;
    let rem = mant & 0x1FFF;
    let mut half = sign | ((exp as u16) << 10) | m10;
    if rem > 0x1000 || (rem == 0x1000 && m10 & 1 != 0) {
        half += 1;
    }
    half
}

fn write_f16(out: &mut [u8], pos: usize, x: f32) {
    out[pos..pos + 2].copy_from_slice(&to_f16(x).to_le_bytes());
}

/// softbox 遮罩：方向 d 與光源中心 c 的夹角小於 half 時全亮，
/// 向外羽化 soft（rad）後歸零。
fn softbox(d: Vec3, c: Vec3, half: f32, soft: f32) -> f32 {
    let dot = d.dot(c).clamp(-1.0, 1.0);
    // dot 越大 = 越接近光中心；cos 遞減。
    let inner = (half - soft).cos();
    let outer = half.cos();
    ((outer - dot) / (outer - inner)).clamp(0.0, 1.0)
}

fn build_environment(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
) -> (wgpu::Texture, wgpu::TextureView) {
    let mut pixels = vec![0u8; (ENV_W * ENV_H * 8) as usize];
    // 三塊 softbox（方向、半角、羽化、強度、色溫）。
    // 強度以「sRGB albedo 0.5 的 diffuse 面 ≈ 顯示 0.45」為校準目標（見
    // dump_calibration 的統計）；softbox 仍 >1 讓金屬高光保留 HDR 頭寸。
    let key = (
        Vec3::new(0.45, 0.75, 0.45).normalize(),
        0.6,
        0.25,
        1.1,
        [1.0, 0.97, 0.92],
    );
    let fill = (
        Vec3::new(-0.7, 0.25, 0.25).normalize(),
        0.85,
        0.35,
        0.3,
        [0.85, 0.9, 1.0],
    );
    let rim = (
        Vec3::new(0.05, 0.45, -0.9).normalize(),
        0.55,
        0.25,
        0.6,
        [1.0, 1.0, 1.0],
    );
    for j in 0..ENV_H {
        let v = (j as f32 + 0.5) / ENV_H as f32;
        // v = 0 是圖片頂端 = +Y；與 shader 的 env_uv 一致。
        let theta = (0.5 - v) * std::f32::consts::PI;
        let y = theta.sin();
        let r = theta.cos();
        for i in 0..ENV_W {
            let u = (i as f32 + 0.5) / ENV_W as f32;
            let phi = (u - 0.5) * std::f32::consts::TAU;
            let d = Vec3::new(r * phi.sin(), y, r * phi.cos()).normalize();
            // 房間底色：上亮下暗的微弱藍灰。
            let mut c: [f32; 3] = [
                (0.055 + (d.y * 0.5 + 0.5) * 0.05),
                (0.06 + (d.y * 0.5 + 0.5) * 0.055),
                (0.075 + (d.y * 0.5 + 0.5) * 0.07),
            ];
            // 地板反彈（暖灰，地平線以下漸強）。
            let floor = ((-d.y).clamp(0.0, 1.0)).sqrt();
            c[0] += 0.09 * floor;
            c[1] += 0.08 * floor;
            c[2] += 0.07 * floor;
            for (center, half, soft, intensity, tint) in [key, fill, rim] {
                let w = softbox(d, center, half, soft) * intensity;
                c[0] += tint[0] * w;
                c[1] += tint[1] * w;
                c[2] += tint[2] * w;
            }
            let p = ((j * ENV_W + i) * 8) as usize;
            write_f16(&mut pixels, p, c[0]);
            write_f16(&mut pixels, p + 2, c[1]);
            write_f16(&mut pixels, p + 4, c[2]);
            write_f16(&mut pixels, p + 6, 1.0);
        }
    }
    // 9 層 mips：base 256×128 到 1×1。wgpu 27 無 generate_mip API，mip 鏈在
    // CPU 端逐層 2×2 box-filter；每層再乘亮度增益——低 mip ≈ 更大角度的環境
    // 平均，近似半徑擴大的 diffuse 積分（讓 diffuse / 高 roughness 取樣
    // 不會比 base 暗太多）。
    let mip_count = ENV_W.ilog2() + 1;
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("env"),
        size: wgpu::Extent3d {
            width: ENV_W,
            height: ENV_H,
            depth_or_array_layers: 1,
        },
        mip_level_count: mip_count,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    // base level。
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(ENV_W * 8),
            rows_per_image: None,
        },
        wgpu::Extent3d {
            width: ENV_W,
            height: ENV_H,
            depth_or_array_layers: 1,
        },
    );
    // f16 LE 解碼回 f32，供 mip box-filter 計算。
    let mut mip: Vec<f32> = pixels
        .chunks(2)
        .map(|c| half_to_f32(u16::from_le_bytes([c[0], c[1]])))
        .collect();
    // mip 1..8。
    for level in 1..mip_count {
        let (w, h) = (ENV_W >> level, ENV_H >> level);
        let gain = 1.0 + (level as f32) * 0.12;
        let prev_w = (w * 2) as usize;
        let mut level_vals: Vec<f32> = Vec::with_capacity((w * h * 4) as usize);
        for j in 0..h as usize {
            for i in 0..w as usize {
                for ch in 0..4 {
                    let mut acc = 0.0f32;
                    for dy in 0..2usize {
                        for dx in 0..2usize {
                            acc += mip[(((j * 2 + dy) * prev_w + (i * 2 + dx)) * 4) + ch];
                        }
                    }
                    level_vals.push(acc * 0.25 * gain);
                }
            }
        }
        let mut level_px = Vec::with_capacity((w * h * 16) as usize);
        for v in &level_vals {
            level_px.extend_from_slice(&to_f16(*v).to_le_bytes());
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: level,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &level_px,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 8),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        mip = level_vals;
    }
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

/// IEEE half → f32。
fn half_to_f32(bits: u16) -> f32 {
    let sign = (bits & 0x8000) as u32;
    let exp = (bits >> 10) & 0x1F;
    let mant = bits & 0x3FF;
    match exp {
        0 => {
            if mant == 0 {
                f32::from_bits(sign << 31)
            } else {
                // subnormal: m * 2^-24
                (mant as f32 * 2f32.powi(-24)) * if sign != 0 { -1.0 } else { 1.0 }
            }
        }
        31 => {
            if mant == 0 {
                f32::INFINITY * if sign != 0 { -1.0 } else { 1.0 }
            } else {
                f32::NAN
            }
        }
        _ => {
            let e = exp as i32 - 15;
            (1.0f32 + (mant as f32) / 1024.0) * 2f32.powi(e) * if sign != 0 { -1.0 } else { 1.0 }
        }
    }
}

fn upload_albedo(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    albedo: &Option<(Vec<u8>, [u32; 2])>,
) -> (wgpu::TextureView, wgpu::Texture) {
    let (rgba, [w, h]) = match albedo {
        Some(x) => x.clone(),
        // 無貼圖：白色 1x1，讓 shader 的 `* base_color` 結果 = baseColorFactor。
        None => (vec![255u8, 255, 255, 255], [1u32, 1u32]),
    };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("albedo"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(w * 4),
            rows_per_image: None,
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    (
        tex.create_view(&wgpu::TextureViewDescriptor::default()),
        tex,
    )
}

/// 離屏渲染一個 GLB 到 `size`×`size` 的 RGBA pixels（固定縮圖鏡頭）。
/// 供 GPU 縮圖服務（`model_thumbs`）用：device 由呼叫方建立一次並重用，
/// 每個 (model, size) 只渲染一次（其餘靠 disk thumbnail cache）。
pub(crate) fn render_offscreen_with_device(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    bytes: &[u8],
    size: u32,
) -> Result<(Vec<u8>, u32), String> {
    let (gpus, center, radius, count, bottom) = parse_glb(bytes)?;
    if count == 0 {
        return Err("model has no primitives".to_string());
    }
    let fov = 45.0f32.to_radians();
    let near = (radius * 0.1).max(1e-3);
    let far = radius * 10.0;
    let mut scene = Scene::build(
        device, queue, &gpus, center, bottom, radius, fov, near, far, size,
    )
    .map_err(|e| format!("GPU setup failed: {e}"))?;
    // Actual GPU target size (rounded up to a multiple of 64).
    let rendered = scene.size();
    let dist = (radius / (fov * 0.5).tan()) * FIT_MARGIN;
    // 固定縮圖鏡頭：微微由上往正面看，顯示 3D 立體感。
    let pixels = scene
        .render(0.0, 0.35, dist, false)
        .map_err(|e| format!("render failed: {e}"))?;
    Ok((pixels, rendered))
}

/// UI：畫 model texture + orbit/zoom 互動。
pub fn view(app: &mut App, ui: &mut Ui, path: &Path) {
    app.gif_player.clear();
    // 注意：ui.ctx() 回傳 &Context（borrow ui），不可跨 mutable ui 使用，
    // 故各處 inline 取用。
    app.model_player.open(path, ui.ctx());
    app.model_player.pump(ui.ctx());

    // 3D 顯示控制（模型 ready 後才顯示）：wireframe + auto-rotate 開關。
    let mut view_changed = false;
    if app.model_player.is_ready() {
        ui.horizontal(|ui| {
            if ui
                .checkbox(&mut app.model_player.wireframe, "Wireframe")
                .changed()
            {
                view_changed = true;
            }
            if ui
                .checkbox(&mut app.model_player.auto_rotate, "Auto-rotate")
                .changed()
            {
                view_changed = true;
            }
        });
    }
    if view_changed {
        app.model_player.apply_view_flags();
    }

    let canvas = ui.available_rect_before_wrap();
    let response = ui.allocate_rect(canvas, egui::Sense::click_and_drag());

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_owned();

    // ---- 互動：orbit（拖曳）+ zoom（滾輪）---------------------------------
    let mut dirty = false;
    // 視角 snap 動畫（gizmo / 雙擊）：每幀推進直到完成，連續重繪與 auto-rotate
    // 同一機制。手動操作（drag/scroll/WASD）會取消動畫。
    if let Some(anim) = app.model_player.anim {
        let cam = anim.advance(Instant::now());
        app.model_player.request_render(cam);
        if cam == anim.to {
            app.model_player.anim = None;
        }
        ui.ctx().request_repaint();
        dirty = true;
    }
    if response.dragged() {
        app.model_player.stop_anim();
        let delta = response.drag_delta();
        let cam = app.model_player.camera;
        let mut next = cam;
        next.yaw += -delta.x * 0.01;
        next.pitch += delta.y * 0.01;
        next.pitch = next.pitch.clamp(-1.5, 1.5);
        app.model_player.request_render(next);
        dirty = true;
    }
    let scroll = ui.input(|i| i.raw_scroll_delta);
    if scroll.y != 0.0 {
        app.model_player.stop_anim();
        let cam = app.model_player.camera;
        let mut next = cam;
        next.zoom *= 1.0 - scroll.y * 0.01;
        next.zoom = next.zoom.clamp(0.1, 10.0);
        app.model_player.request_render(next);
        dirty = true;
    }
    // WASD 鍵盤旋轉（持續按下時連續 orbit；方向與滑鼠拖曳一致：
    // A/D = yaw 左/右、W/S = pitch 上/下）。文字欄位擁有鍵盤時不搶字。
    if app.model_player.is_ready() && !app.text_focused {
        let (kw, ka, ks, kd) = ui.ctx().input(|i| {
            (
                i.key_down(egui::Key::W),
                i.key_down(egui::Key::A),
                i.key_down(egui::Key::S),
                i.key_down(egui::Key::D),
            )
        });
        if kw || ka || ks || kd {
            app.model_player.stop_anim();
            let dt = ui.ctx().input(|i| i.stable_dt);
            let cam = app.model_player.camera;
            let mut next = cam;
            next.yaw += KEY_ORBIT_SPEED * dt * (i32::from(ka) - i32::from(kd)) as f32;
            next.pitch += KEY_ORBIT_SPEED * dt * (i32::from(ks) - i32::from(kw)) as f32;
            next.pitch = next.pitch.clamp(-1.5, 1.5);
            app.model_player.request_render(next);
            ui.ctx().request_repaint();
            dirty = true;
        }
    }
    // 雙擊 = 重設視角（3/4 home 視，帶補間動畫）。
    if response.double_clicked() {
        let home = Camera::new();
        app.model_player.animate_to(home.yaw, home.pitch);
        dirty = true;
    }
    // 自動旋轉：啟用時連續 orbit（每幀推進 yaw 並重繪），形成動畫迴圈；
    // 視角 snap 動畫進行中不搶方向。
    if app.model_player.auto_rotate
        && app.model_player.is_ready()
        && app.model_player.anim.is_none()
    {
        let cam = app.model_player.camera;
        let mut next = cam;
        let dt = ui.ctx().input(|i| i.stable_dt);
        next.yaw += 0.6 * dt;
        app.model_player.request_render(next);
        ui.ctx().request_repaint();
    }

    // ---- 畫 -----------------------------------------------------------------
    let center = canvas.center();
    let available = canvas.size();
    // 維持模型 aspect（內部 1:1），fit 進畫布。
    let scale = (available.x / WIDTH as f32).min(available.y / HEIGHT as f32);
    let size = Vec2::new(WIDTH as f32 * scale, HEIGHT as f32 * scale);

    match &app.model_player.texture {
        Some(texture) => {
            let rect = egui::Rect::from_center_size(center, size);
            ui.painter().image(
                texture.id(),
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        None => {
            let status = match &app.model_player.error {
                Some(e) => format!("Failed to load {file_name}\n{e}"),
                None => format!("Loading {file_name}…"),
            };
            let color = if app.canvas_dark {
                egui::Color32::from_gray(200)
            } else {
                egui::Color32::WHITE
            };
            ui.painter().text(
                center,
                egui::Align2::CENTER_CENTER,
                status,
                egui::FontId::proportional(14.0),
                color,
            );
        }
    }

    // HUD：orbit 提示 + 元資訊 + XYZ 視角 gizmo（右上角）。
    gizmo(ui, app, canvas);
    let hint = "Drag or WASD to orbit · Scroll to zoom · Double-click to reset";
    let label = if let Some((prims, verts)) = app.model_player.meta() {
        format!("{file_name}   {prims} primitive(s), {verts} vertices   ·   {hint}")
    } else {
        hint.to_string()
    };
    ui.painter().text(
        egui::pos2(canvas.left() + 8.0, canvas.top() + 8.0),
        egui::Align2::LEFT_TOP,
        label,
        egui::FontId::proportional(12.0),
        if app.canvas_dark {
            egui::Color32::from_gray(180)
        } else {
            egui::Color32::from_gray(90)
        },
    );

    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Image);
        node.set_label(file_name.as_str());
    });

    if dirty {
        ui.ctx().request_repaint();
    }
    // 模型是靜態的：只在有互動時重繪（上面 dirty 已 request_repaint），
    // 不跑 60fps 迴圈。首幀前需要定期檢查 background thread 的 frame。
    if !app.model_player.is_ready() {
        ui.ctx().request_repaint_after(Duration::from_millis(50));
    }
}

/// 俯視（Y 軸）視角的 pitch；接近 ±π/2 但不觸及 look_at 的 up 向量奇異點。
const TOP_PITCH: f32 = 1.45;

/// 畫右上角的 XYZ 視角 gizmo（純 egui，不走 GPU）：三根軸線 + 端點圓 + 字標，
/// 點哪根軸就 snap 到該軸視圖（帶補間動畫，行為對齊參考檢視器的 triad）。
fn gizmo(ui: &mut Ui, app: &mut App, canvas: egui::Rect) {
    if !app.model_player.is_ready() {
        return;
    }
    let cam = app.model_player.camera;
    // 視基：dir = 中心→相機；f = 視線；right = f × Y；up = right × f。
    // |pitch| ≤ 1.5 < π/2 時 f × Y 不為零（clamp 保證）。
    let d = cam.direction();
    let f = -d;
    let right = f.cross(Vec3::Y).normalize();
    let up = right.cross(f).normalize();
    let center = egui::pos2(canvas.right() - 44.0, canvas.top() + 46.0);
    let radius = 24.0;
    let text_color = if app.canvas_dark {
        egui::Color32::from_gray(190)
    } else {
        egui::Color32::from_gray(80)
    };
    let painter = ui.painter();
    // (世界軸, 顏色, 字標, snap 目標 yaw/pitch)。
    let axes: [(Vec3, egui::Color32, &str, (f32, f32)); 3] = [
        (
            Vec3::X,
            egui::Color32::from_rgb(235, 92, 80),
            "X",
            (std::f32::consts::FRAC_PI_2, 0.0),
        ),
        (
            Vec3::Y,
            egui::Color32::from_rgb(98, 200, 106),
            "Y",
            (0.0, TOP_PITCH),
        ),
        (
            Vec3::Z,
            egui::Color32::from_rgb(94, 134, 245),
            "Z",
            (0.0, 0.0),
        ),
    ];
    for (axis, color, label, snap) in axes {
        // 軸在螢幕上的方向（egui y 向下），拉到全長。
        let mut s = Vec2::new(axis.dot(right), -axis.dot(up));
        if s.length() < 0.05 {
            s = Vec2::new(0.0, 1.0); // 軸直指鏡頭：隨便畫個方向，端點在中心附近
        } else {
            s = s / s.length();
        }
        let end = center + s * radius;
        let hit = ui.interact(
            egui::Rect::from_center_size(end, egui::vec2(18.0, 18.0)),
            ui.id().with(format!("gizmo-{label}")),
            egui::Sense::click(),
        );
        if hit.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        painter.line(vec![center, end], egui::Stroke::new(1.5, color));
        painter.circle_filled(end, 5.5, color);
        painter.circle_stroke(end, 5.5, egui::Stroke::new(1.0, text_color));
        painter.text(
            end + s * 10.0,
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::monospace(11.0),
            text_color,
        );
        if hit.clicked() {
            app.model_player.animate_to(snap.0, snap.1);
            ui.ctx().request_repaint();
        }
    }
}

const CODE: &str = r#"
struct Uniforms {
    mvp: mat4x4<f32>,
    cam_pos: vec3<f32>,
};
@group(0) @binding(2)
var<uniform> u: Uniforms;

// 每 primitive 的 baseColorFactor（glTF 語義：baseColor = texture * factor，
// 無貼圖時 texture 為白 1x1，故結果 = factor）。
struct PrimUniforms {
    base_color: vec4<f32>,
}
@group(0) @binding(3)
var<uniform> prim: PrimUniforms;

// 每 primitive 的 metallic / roughness 因子。
struct MatUniforms {
    metallic: f32,
    roughness: f32,
}
@group(0) @binding(4)
var<uniform> mat: MatUniforms;

@group(0) @binding(0)
var smp: sampler;
@group(0) @binding(1)
var albedo: texture_2d<f32>;

// 共享 IBL 環境圖（equirect HDR，mip 預過濾）。
@group(0) @binding(5)
var env_smp: sampler;
@group(0) @binding(6)
var env: texture_2d<f32>;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) n: vec3<f32>,
    @location(2) uv: vec2<f32>,
};

@vertex
fn vs_main(
    @location(0) p: vec3<f32>,
    @location(1) n: vec3<f32>,
    @location(2) uv: vec2<f32>,
) -> VOut {
    var o: VOut;
    o.pos = u.mvp * vec4<f32>(p, 1.0);
    o.world = p; // 幾何已為世界座標（無 model transform）
    o.n = n;
    o.uv = uv;
    return o;
}

// 世界方向 → equirect UV；與 CPU 端 build_environment 的參數化一致（頂端 = +Y）。
fn env_uv(d: vec3<f32>) -> vec2<f32> {
    let t = asin(clamp(d.y, -1.0, 1.0));
    return vec2<f32>(atan2(d.x, d.z) * 0.15915494 + 0.5, 0.5 - t * 0.31830988);
}

// ACES filmic 近似（Narkowicz）：中間調比 gamma 2.2 更飽和、高光不硬飽和。
fn aces(x: vec3<f32>) -> vec3<f32> {
    return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), vec3<f32>(0.0), vec3<f32>(1.0));
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    let alb = textureSample(albedo, smp, in.uv) * prim.base_color;
    let albedo = vec3<f32>(alb.r, alb.g, alb.b);
    let n = normalize(in.n);
    let v = normalize(u.cam_pos - in.world);
    let metallic = clamp(mat.metallic, 0.0, 1.0);
    let roughness = clamp(mat.roughness, 0.08, 1.0);

    // --- Diffuse IBL：法線方向取高 mip（≈ 局部半球平均），metal 無 diffuse ---
    let diff_env = vec3<f32>(textureSampleLevel(env, env_smp, env_uv(n), 6.0).rgb);
    let diffuse = albedo * diff_env * (1.0 - metallic);

    // --- Specular：反射方向 + mip 預過濾（roughness 越大越模糊）
    //     + Schlick Fresnel；metal 的 F0 = albedo（彩色高光）。
    let r = reflect(-v, n);
    let spec_env = vec3<f32>(textureSampleLevel(env, env_smp, env_uv(r), roughness * 6.0).rgb);
    let f0 = mix(vec3<f32>(0.04), albedo, metallic);
    let fresnel = f0 + (1.0 - f0) * pow(1.0 - max(dot(n, v), 0.0), 5.0);
    // 越粗糙高光能量越分散（mip 預過濾已處理一部分，再補一筆衰減）。
    let spec = spec_env * fresnel * (1.0 - roughness * 0.45);

    // 微小 ambient floor 避免陰面死黑。
    let lit = diffuse + spec + vec3<f32>(0.015);
    let out = pow(aces(lit), vec3<f32>(1.0 / 2.2));
    return vec4<f32>(out, 1.0);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    // 視角 snap 動畫：起點 = from、超過時限 = to（easeInOutCubic 端點）。
    #[test]
    fn camera_anim_eases_from_to_target() {
        let from = Camera {
            yaw: 0.0,
            pitch: 0.0,
            zoom: 0.2,
        };
        let to = Camera {
            yaw: std::f32::consts::FRAC_PI_4,
            pitch: 0.4,
            zoom: 1.0,
        };
        let anim = CameraAnim {
            from,
            to,
            start: Instant::now(),
        };
        assert_eq!(anim.advance(anim.start), from, "t=0 must be the start");
        assert_eq!(
            anim.advance(anim.start + Duration::from_secs(1)),
            to,
            "past the deadline must land exactly on the target"
        );
    }

    // animate_to 走最短路徑：yaw 差超過 π 時反方向補間。
    #[test]
    fn animate_to_takes_shortest_yaw_path() {
        let mut player = ModelPlayer::default();
        player.camera = Camera {
            yaw: 0.0,
            pitch: 0.0,
            zoom: 1.0,
        };
        player.animate_to(std::f32::consts::TAU - 0.1, 0.0);
        let anim = player.anim.expect("animate_to must start an animation");
        // 目標 2π-0.1 ≡ -0.1；最短路徑是 yaw: 0 → -0.1（而非轉一整圈）。
        assert!((anim.to.yaw + 0.1).abs() < 1e-6, "to.yaw: {}", anim.to.yaw);
        assert!(anim.to.yaw > -1.0 && anim.to.yaw < 0.0);
    }

    // 兩個三角形（不同顏色 primitive）的最小 GLB fixture。
    static FIXTURE: &[u8] = include_bytes!("../fixtures/model-test.glb");

    #[test]
    fn parse_glb_reads_two_primitives() {
        let (gpus, center, radius, vertices, _bottom) = parse_glb(FIXTURE).expect("parse fixture");
        assert_eq!(gpus.len(), 2, "two triangle primitives");
        assert_eq!(vertices, 6, "3 verts per primitive");
        for gp in &gpus {
            assert_eq!(gp.index_data.len(), 3);
        }
        // baseColorFactor 被讀取：prim0 紅、prim1 綠。
        let (r, g) = (gpus[0].base_color, gpus[1].base_color);
        assert!(
            r[0] > 0.9 && r[1] < 0.2 && r[2] < 0.2,
            "prim0 should be red: {r:?}"
        );
        assert!(
            g[1] > 0.9 && g[0] < 0.2 && g[2] < 0.2,
            "prim1 should be green: {g:?}"
        );
        // 兩個三角形 x∈[0,3]，中心 x=1.5。
        assert!((center.x - 1.5).abs() < 1e-3);
        assert!(radius > 0.0);
    }

    #[test]
    fn parse_glb_rejects_non_glb() {
        assert!(parse_glb(b"not a glb").is_err());
    }

    // 無 mesh / 無 primitive 的 GLB → 「no triangle primitives found」。
    static EMPTY: &[u8] = include_bytes!("../fixtures/model-empty.glb");

    #[test]
    fn parse_glb_rejects_empty_model() {
        match parse_glb(EMPTY) {
            Ok(_) => panic!("empty model must fail"),
            Err(e) => assert!(e.contains("no triangle primitives"), "got: {e}"),
        }
    }

    // KHR_draco_mesh_compression primitive → 明確的「不支援」錯誤（而非讀取失敗）。
    static DRACO: &[u8] = include_bytes!("../fixtures/model-draco.glb");

    #[test]
    fn parse_glb_rejects_draco() {
        match parse_glb(DRACO) {
            Ok(_) => panic!("draco model must fail"),
            Err(e) => assert!(
                e.contains("Draco"),
                "expected a clear Draco-unsupported error, got: {e}"
            ),
        }
    }

    // EXT_meshopt_compression bufferView → 明確的「不支援」錯誤。
    static MESHOPT: &[u8] = include_bytes!("../fixtures/model-meshopt.glb");

    #[test]
    fn parse_glb_rejects_meshopt() {
        match parse_glb(MESHOPT) {
            Ok(_) => panic!("meshopt model must fail"),
            Err(e) => assert!(
                e.contains("meshopt"),
                "expected a clear meshopt-unsupported error, got: {e}"
            ),
        }
    }

    /// 完整 GPU 路徑：parse → Scene::build → 單 pass 多-primitive render →
    /// readback。無 GPU adapter 的環境（CI）直接 skip。
    #[test]
    fn render_multi_primitive_offscreen() {
        let (gpus, center, radius, _vertices, bottom) = parse_glb(FIXTURE).expect("parse fixture");

        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: Backends::all(),
            ..Default::default()
        });
        let adapter =
            match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                ..Default::default()
            })) {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("skip render test: no GPU adapter ({e})");
                    return;
                }
            };
        let (device, queue) =
            match pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("lumiere-model-test"),
                ..Default::default()
            })) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("skip render test: device request failed ({e})");
                    return;
                }
            };

        let fov = 45.0f32.to_radians();
        let near = (radius * 0.01).max(0.001);
        let far = radius * 10.0;
        let scene = Scene::build(
            &device, &queue, &gpus, center, bottom, radius, fov, near, far, WIDTH,
        )
        .expect("build scene");

        // 正前方 + 微仰視；距離 = fit。
        let fit_dist = radius / (fov * 0.5).tan() * FIT_MARGIN;
        let mut scene = scene;
        let pixels = scene.render(0.0, 0.18, fit_dist, false).expect("render");

        assert_eq!(pixels.len(), (WIDTH * HEIGHT * 4) as usize);
        // 前景 = 背景色 (24,26,32) 之外的像素；兩個三角形必須被畫出。
        let fg = pixels
            .chunks(4)
            .filter(|px| !(px[0] < 40 && px[1] < 40 && px[2] < 48))
            .count();
        let ratio = fg as f64 / (WIDTH * HEIGHT) as f64;
        assert!(
            ratio > 0.005,
            "foreground too small: {ratio} (two triangles should be visible)"
        );
        // baseColorFactor 必須生效：prim0 紅 [1,0.1,0.1]、prim1 綠 [0.1,1,0.1]。
        // IBL 下亮度高，色相差距縮小，用較鬆的 > 50% 差距判斷。
        let red = pixels
            .chunks(4)
            .filter(|px| {
                px[0] as u32 > 50
                    && px[0] as u32 * 5 > px[1] as u32 * 4
                    && px[0] as u32 * 5 > px[2] as u32 * 4
            })
            .count();
        let green = pixels
            .chunks(4)
            .filter(|px| {
                px[1] as u32 > 50
                    && px[1] as u32 * 5 > px[0] as u32 * 4
                    && px[1] as u32 * 5 > px[2] as u32 * 4
            })
            .count();
        assert!(
            red > 0 && green > 0,
            "baseColorFactor not applied: red={red} green={green}"
        );
    }

    /// wireframe 管線（PolygonMode::Line）渲染成功、畫出線條、且輸出與 solid 不同
    /// （證明管線切換生效）。
    #[test]
    fn render_wireframe_differs_from_solid() {
        let (gpus, center, radius, _vertices, bottom) = parse_glb(FIXTURE).expect("parse fixture");

        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: Backends::all(),
            ..Default::default()
        });
        let adapter =
            match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                ..Default::default()
            })) {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("skip: no GPU adapter ({e})");
                    return;
                }
            };
        let (device, queue) = match request_model_device(&adapter) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("skip: device request failed ({e})");
                return;
            }
        };

        let fov = 45.0f32.to_radians();
        let near = (radius * 0.01).max(0.001);
        let far = radius * 10.0;
        let fit_dist = radius / (fov * 0.5).tan() * FIT_MARGIN;

        let mut scene = Scene::build(
            &device, &queue, &gpus, center, bottom, radius, fov, near, far, WIDTH,
        )
        .expect("build scene");
        let solid = scene
            .render(0.0, 0.18, fit_dist, false)
            .expect("solid render");
        let wire = scene
            .render(0.0, 0.18, fit_dist, true)
            .expect("wireframe render");

        assert_eq!(wire.len(), (WIDTH * HEIGHT * 4) as usize);
        let fg = wire
            .chunks(4)
            .filter(|px| !(px[0] < 40 && px[1] < 40 && px[2] < 48))
            .count();
        assert!(fg > 0, "wireframe should draw lines");
        assert_ne!(solid, wire, "wireframe output should differ from solid");
    }
}
