//! Pictures of one window with Windows.Graphics.Capture, for the Windows GUI
//! host.
//!
//! A capture sends a picture when the window's content changes, and one when
//! it starts; a window that does not change sends nothing more, and a
//! minimized or wholly off-screen one sends nothing at all. Each picture is
//! copied off the GPU into memory as BGRA, the visible window with its frame
//! and title bar, the alpha channel carrying the rounded corners. Covered and
//! partly off-screen windows are pictured whole.
//!
//! Pictures arrive on threads of the Windows thread pool. The first capture
//! keeps COM's multithreaded apartment alive for the process
//! (`CoIncrementMTAUsage`) without joining the calling thread to it, as
//! `media_foundation` does.

use std::io;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{E_FAIL, HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{AgileReference, IInspectable, Interface};

/// The pixel format of every capture.
const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

/// Frames the pool holds; two lets one be copied while the next arrives.
const BUFFERS: i32 = 2;

/// One picture of a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedImage {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Tightly packed BGRA rows, top row first.
    pub pixels: Vec<u8>,
    /// When Windows captured it, on the clock of `QueryPerformanceCounter`.
    pub time: Duration,
}

/// What a capture could turn off or on, for a log line: Windows refuses
/// each of these on builds that do not have them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureOptions {
    /// The yellow border Windows draws around a captured window is off.
    pub border_off: bool,
    /// The pointer is left out of the pictures.
    pub cursor_off: bool,
    /// Menus, dropdowns and owned dialogs over the window are in its
    /// pictures, cut at its edge.
    pub secondary_windows: bool,
}

/// Whether this Windows can capture windows at all.
pub fn supported() -> bool {
    mta();
    GraphicsCaptureSession::IsSupported().unwrap_or(false)
}

/// Keeps the multithreaded apartment alive for the process, once.
fn mta() {
    static DONE: OnceLock<()> = OnceLock::new();
    DONE.get_or_init(|| {
        // SAFETY: plain call; the cookie is never handed to
        // CoDecrementMTAUsage, so the apartment lives as long as the process.
        let _ = unsafe { CoIncrementMTAUsage() };
    });
}

/// The GPU device captures copy their pictures through. One serves every
/// capture of a host.
pub struct CaptureDevice {
    device: ID3D11Device,
    /// The immediate context is not free-threaded; captures take turns.
    context: Mutex<ID3D11DeviceContext>,
    /// The device as WinRT sees it, reachable from any thread.
    winrt: AgileReference<IDirect3DDevice>,
}

impl std::fmt::Debug for CaptureDevice {
    /// Nothing to show but the name.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CaptureDevice").finish_non_exhaustive()
    }
}

impl CaptureDevice {
    /// A device on the GPU, or on Windows' software rasterizer (WARP) on a
    /// machine without one.
    pub fn new() -> io::Result<Self> {
        mta();
        let (device, context) = device(D3D_DRIVER_TYPE_HARDWARE)
            .or_else(|_| device(D3D_DRIVER_TYPE_WARP))
            .map_err(io::Error::other)?;
        // Pictures are copied on pool threads while others start captures.
        if let Ok(multithread) = device.cast::<ID3D11Multithread>() {
            // SAFETY: plain call on a live device.
            let _ = unsafe { multithread.SetMultithreadProtected(true) };
        }
        let dxgi: IDXGIDevice = device.cast().map_err(io::Error::other)?;
        // SAFETY: `dxgi` is the live device's DXGI interface.
        let winrt: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .and_then(|inspectable| inspectable.cast())
            .map_err(io::Error::other)?;
        let winrt = AgileReference::new(&winrt).map_err(io::Error::other)?;
        Ok(Self {
            device,
            context: Mutex::new(context),
            winrt,
        })
    }

    /// Whether the GPU device is lost (a driver update or reset, a GPU that
    /// went away): its captures deliver nothing more, and a new device and
    /// new captures are needed.
    pub fn lost(&self) -> bool {
        // SAFETY: plain query on a live device.
        unsafe { self.device.GetDeviceRemovedReason() }.is_err()
    }

    /// Copies the top-left `width` by `height` pixels of `texture` into
    /// memory, through `staging`, a CPU-readable texture made or remade
    /// here at that size.
    fn read(
        &self,
        texture: &ID3D11Texture2D,
        staging: &mut Option<(ID3D11Texture2D, u32, u32)>,
        width: u32,
        height: u32,
    ) -> windows::core::Result<Vec<u8>> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` is writable.
        unsafe { texture.GetDesc(&mut desc) };
        let fits = matches!(staging, Some((_, w, h)) if *w == width && *h == height);
        if !fits {
            let wanted = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut made = None;
            // SAFETY: `wanted` describes a CPU-readable texture; `made` is writable.
            unsafe {
                self.device
                    .CreateTexture2D(&wanted, None, Some(&mut made))?
            };
            *staging = made.map(|texture| (texture, width, height));
        }
        let Some((target, _, _)) = staging.as_ref() else {
            return Err(windows::core::Error::from_hresult(E_FAIL));
        };
        let context = self
            .context
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let area = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: width,
            bottom: height,
            back: 1,
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: both textures live on this device and share the format;
        // `area` lies inside the source (the caller checked its size) and
        // has the staging texture's size.
        unsafe {
            context.CopySubresourceRegion(target, 0, 0, 0, 0, texture, 0, Some(&area));
            context.Map(target, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }
        let row = width as usize * 4;
        let mut pixels = vec![0_u8; row * height as usize];
        for (y, out) in pixels.chunks_exact_mut(row).enumerate() {
            // SAFETY: the mapping holds `height` rows `RowPitch` bytes apart,
            // each at least `row` bytes long, until the unmap below.
            let source = unsafe {
                std::slice::from_raw_parts(
                    mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize),
                    row,
                )
            };
            out.copy_from_slice(source);
        }
        // SAFETY: the texture mapped above.
        unsafe { context.Unmap(target, 0) };
        Ok(pixels)
    }
}

/// A D3D11 device of `driver` that can draw BGRA.
fn device(driver: D3D_DRIVER_TYPE) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut device = None;
    let mut context = None;
    // SAFETY: the out parameters are writable; no adapter means the default.
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }
    match (device, context) {
        (Some(device), Some(context)) => Ok((device, context)),
        _ => Err(windows::core::Error::from_hresult(E_FAIL)),
    }
}

/// A running capture of one window. Dropping it stops the capture; a
/// picture being delivered at that moment may still arrive.
pub struct WindowCapture {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    token: i64,
    options: CaptureOptions,
}

impl std::fmt::Debug for WindowCapture {
    /// The options that took.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowCapture")
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// What the delivery callback keeps between pictures.
struct Delivery {
    size: SizeInt32,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
}

impl WindowCapture {
    /// Starts capturing the top-level window whose handle is `window`, with
    /// the border and the pointer off and secondary windows in where this
    /// Windows allows it, and calls `deliver` with each picture on a thread
    /// of the pool, at most one every `min_interval` however often the window
    /// changes, which keeps copies off the GPU to the pace the caller uses.
    /// Windows asks the user nothing for this.
    pub fn start(
        device: &Arc<CaptureDevice>,
        window: isize,
        min_interval: Duration,
        deliver: impl Fn(CapturedImage) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        mta();
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(io::Error::other)?;
        // SAFETY: any window handle value is accepted; one that names no
        // window makes the call fail.
        let item: GraphicsCaptureItem =
            unsafe { interop.CreateForWindow(HWND(window as *mut _)) }.map_err(io::Error::other)?;
        let size = item.Size().map_err(io::Error::other)?;
        let winrt = device.winrt.resolve().map_err(io::Error::other)?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, FORMAT, BUFFERS, size)
            .map_err(io::Error::other)?;
        let session = pool.CreateCaptureSession(&item).map_err(io::Error::other)?;
        let options = CaptureOptions {
            border_off: session.SetIsBorderRequired(false).is_ok(),
            cursor_off: session.SetIsCursorCaptureEnabled(false).is_ok(),
            secondary_windows: session.SetIncludeSecondaryWindows(true).is_ok(),
        };
        // In 100 ns units; Windows builds without the property keep their default.
        let ticks = i64::try_from(min_interval.as_nanos() / 100).unwrap_or(i64::MAX);
        let _ = session.SetMinUpdateInterval(TimeSpan { Duration: ticks });
        let state = Mutex::new(Delivery {
            size,
            staging: None,
        });
        let device = device.clone();
        let handler =
            TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |pool, _| {
                if let Some(pool) = pool.as_ref() {
                    let mut state = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(image) = next_picture(&device, pool, &mut state)? {
                        drop(state);
                        deliver(image);
                    }
                }
                Ok(())
            });
        let token = pool.FrameArrived(&handler).map_err(io::Error::other)?;
        session.StartCapture().map_err(io::Error::other)?;
        Ok(Self {
            session,
            pool,
            token,
            options,
        })
    }

    /// What the capture could turn off or on.
    pub fn options(&self) -> CaptureOptions {
        self.options
    }
}

/// Takes the pool's next picture into memory, or `None` when it has none or
/// the picture does not fit the pool's buffers (the window just grew; the
/// buffers are made larger and the next picture fits).
fn next_picture(
    device: &CaptureDevice,
    pool: &Direct3D11CaptureFramePool,
    state: &mut Delivery,
) -> windows::core::Result<Option<CapturedImage>> {
    let Ok(frame) = pool.TryGetNextFrame() else {
        return Ok(None);
    };
    let content = frame.ContentSize()?;
    let time = frame.SystemRelativeTime()?;
    let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
    // SAFETY: the surface of a live frame is a D3D11 texture.
    let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `desc` is writable.
    unsafe { texture.GetDesc(&mut desc) };
    if content != state.size {
        state.size = content;
        pool.Recreate(&device.winrt.resolve()?, FORMAT, BUFFERS, content)?;
    }
    let (Ok(width), Ok(height)) = (u32::try_from(content.Width), u32::try_from(content.Height))
    else {
        return Ok(None);
    };
    if width == 0 || height == 0 || width > desc.Width || height > desc.Height {
        return Ok(None);
    }
    let pixels = device.read(&texture, &mut state.staging, width, height)?;
    let _ = frame.Close();
    Ok(Some(CapturedImage {
        width,
        height,
        pixels,
        // In 100 ns units.
        time: Duration::from_nanos(time.Duration.max(0).cast_unsigned() * 100),
    }))
}

/// The time now on the clock of [`CapturedImage::time`]: the performance
/// counter, in the 100 ns units a picture's time has.
pub fn clock_now() -> Duration {
    use windows_sys::Win32::System::Performance::{
        QueryPerformanceCounter, QueryPerformanceFrequency,
    };
    let (mut count, mut frequency) = (0_i64, 0_i64);
    // SAFETY: both write one i64 through the pointer; they cannot fail on
    // Windows XP and later.
    unsafe {
        QueryPerformanceCounter(&raw mut count);
        QueryPerformanceFrequency(&raw mut frequency);
    }
    let ticks = u128::try_from(count.max(0)).unwrap_or(0);
    let per_second = u128::try_from(frequency.max(1)).unwrap_or(1);
    let hundreds = ticks * 10_000_000 / per_second;
    Duration::from_nanos(u64::try_from(hundreds * 100).unwrap_or(u64::MAX))
}

impl Drop for WindowCapture {
    /// Stops the capture.
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
