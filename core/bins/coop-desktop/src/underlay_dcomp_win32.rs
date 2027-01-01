//! Win32 DirectComposition/D3D11/DXGI/GDI bindings for `underlay_dcomp`.
use super::*;
use std::sync::OnceLock;

const S_OK: i32 = 0;
const WAIT_TIMEOUT_HR: i32 = 0x0000_0102;
const D3D_DRIVER_TYPE_UNKNOWN: u32 = 0;
const D3D_DRIVER_TYPE_HARDWARE: u32 = 1;
const D3D_DRIVER_TYPE_WARP: u32 = 5;
const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
const D3D11_CREATE_DEVICE_BGRA_SUPPORT: u32 = 0x20;
const D3D11_SDK_VERSION: u32 = 7;
const DXGI_FORMAT_B8G8R8A8_UNORM: u32 = 87;
const IID_IDXGISURFACE: Guid = Guid { data1: 0xcafc_b56c, data2: 0x6ac3, data3: 0x4889, data4: [0xbf, 0x47, 0x9e, 0x23, 0xbb, 0xd2, 0x60, 0xec] };
const IID_IDXGIKEYEDMUTEX: Guid = Guid { data1: 0x9d8e_1289, data2: 0xd7b3, data3: 0x465f, data4: [0x81, 0x26, 0x25, 0x0e, 0x34, 0x9a, 0xf8, 0x5d] };
const MONITOR_DEFAULTTOPRIMARY: u32 = 2;
const FILE_MAP_READ: u32 = 0x0004;
const DIB_RGB_COLORS: u32 = 0;
const SRCCOPY: u32 = 0x00CC_0020;
const DCX_CACHE: u32 = 0x0000_0002;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Guid { pub data1: u32, pub data2: u16, pub data3: u16, pub data4: [u8; 8] }

const IID_IDXGIFACTORY1: Guid = Guid { data1: 0x770a_ae78, data2: 0xf26f, data3: 0x4dba, data4: [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87] };
const IID_IDXGIDEVICE: Guid = Guid { data1: 0x54ec_77fa, data2: 0x1377, data3: 0x44e6, data4: [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c] };
const IID_ID3D11DEVICE1: Guid = Guid { data1: 0xa04b_fb29, data2: 0x08ef, data3: 0x43d6, data4: [0xa4, 0x9c, 0xa9, 0xbd, 0xbd, 0xcb, 0xe6, 0x86] };
const IID_ID3D11TEXTURE2D: Guid = Guid { data1: 0x6f15_aaf2, data2: 0xd208, data3: 0x4e89, data4: [0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c] };
const IID_IDCOMPOSITIONDEVICE: Guid = Guid { data1: 0xc37e_a93a, data2: 0xe7aa, data3: 0x450d, data4: [0xb1, 0x6f, 0x97, 0x46, 0xcb, 0x04, 0x07, 0xf3] };

#[repr(C)] #[derive(Clone, Copy, Default)] struct Luid { low_part: u32, high_part: i32 }
#[repr(C)] #[derive(Clone, Copy, Default)] struct WinRect { left: i32, top: i32, right: i32, bottom: i32 }
#[repr(C)] #[derive(Clone, Copy)] struct D2dRectF { left: f32, top: f32, right: f32, bottom: f32 }
#[repr(C)] struct DxgiSampleDesc { count: u32, quality: u32 }
#[repr(C)] struct DxgiAdapterDesc1 {
    description: [u16; 128], vendor_id: u32, device_id: u32, sub_sys_id: u32, revision: u32,
    dedicated_video_memory: usize, dedicated_system_memory: usize, shared_system_memory: usize,
    adapter_luid: Luid, flags: u32,
}
#[repr(C)] struct DxgiOutputDesc {
    device_name: [u16; 32], desktop_coordinates: WinRect,
    attached_to_desktop: i32, rotation: u32, monitor: *mut c_void,
}
#[repr(C)] struct D3d11Texture2dDesc {
    width: u32, height: u32, mip_levels: u32, array_size: u32, format: u32,
    sample_desc: DxgiSampleDesc, usage: u32, bind_flags: u32, cpu_access_flags: u32, misc_flags: u32,
}
#[repr(C)] struct BitmapInfoHeader {
    bi_size: u32, bi_width: i32, bi_height: i32, bi_planes: u16, bi_bit_count: u16, bi_compression: u32,
    bi_size_image: u32, bi_x_pels_per_meter: i32, bi_y_pels_per_meter: i32, bi_clr_used: u32, bi_clr_important: u32,
}
#[repr(C)] struct BitmapInfo { bmi_header: BitmapInfoHeader, bmi_colors: [u32; 1] }

unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, proc_name: *const u8) -> *const c_void;
    fn MapViewOfFile(h: *mut c_void, access: u32, hi: u32, lo: u32, len: usize) -> *mut c_void;
    fn UnmapViewOfFile(base_addr: *const c_void) -> i32;
    fn MonitorFromWindow(hwnd: *mut c_void, flags: u32) -> *mut c_void;
    fn GetDC(hwnd: *mut c_void) -> *mut c_void;
    fn GetDCEx(hwnd: *mut c_void, hrgn_clip: *mut c_void, flags: u32) -> *mut c_void;
    fn ReleaseDC(hwnd: *mut c_void, hdc: *mut c_void) -> i32;
}

pub struct ComPtr(*mut c_void);
// SAFETY: D3D11/DXGI/DComp COM interfaces are accessed only under `&mut self` / `Mutex`.
unsafe impl Send for ComPtr {}
impl std::fmt::Debug for ComPtr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "ComPtr({:p})", self.0) }
}
impl ComPtr {
    pub fn from_raw(ptr: *mut c_void) -> Option<Self> { (!ptr.is_null()).then_some(Self(ptr)) }
    pub const fn as_ptr(&self) -> *mut c_void { self.0 }
    pub unsafe fn vtable_fn(&self, index: usize) -> *const c_void {
        // SAFETY: COM object begins with a valid vtable pointer and verified slot index.
        unsafe { *(*(self.0 as *const *const *const c_void)).add(index) }
    }
    pub fn query_interface(&self, iid: &Guid) -> Option<Self> {
        type QiFn = unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
        let mut out = std::ptr::null_mut();
        // SAFETY: Slot 0 is IUnknown::QueryInterface on every COM interface.
        let hr = unsafe { std::mem::transmute::<*const c_void, QiFn>(self.vtable_fn(0))(self.0, iid, &mut out) };
        (hr >= 0).then(|| Self::from_raw(out)).flatten()
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
        if !self.0.is_null() {
            // SAFETY: Slot 2 is IUnknown::Release on every COM interface.
            unsafe { let _ = std::mem::transmute::<*const c_void, ReleaseFn>(self.vtable_fn(2))(self.0); }
        }
    }
}

pub struct MappedViewGuard { ptr: *mut c_void, len: usize }
impl MappedViewGuard {
    pub fn map_read(handle: *mut c_void, len: usize) -> Option<Self> {
        if handle.is_null() || len == 0 { return None; }
        // SAFETY: Maps read-only view of owned Win32 file-mapping handle.
        let ptr = unsafe { MapViewOfFile(handle, FILE_MAP_READ, 0, 0, len) };
        (!ptr.is_null()).then_some(Self { ptr, len })
    }
    pub fn copy_to_vec(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.len);
        let base = self.ptr as *const u8;
        // SAFETY: volatile byte copy avoids forming a `&[u8]` over cross-process shared memory.
        for idx in 0..self.len {
            out.push(unsafe { std::ptr::read_volatile(base.add(idx)) });
        }
        out
    }
}
impl Drop for MappedViewGuard {
    fn drop(&mut self) {
        // SAFETY: Unmaps the view obtained from `MapViewOfFile`.
        if !self.ptr.is_null() { unsafe { let _ = UnmapViewOfFile(self.ptr); } }
    }
}

type CreateDxgiFactory1Fn = unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> i32;
type D3d11CreateDeviceFn = unsafe extern "system" fn(
    *mut c_void, u32, *mut c_void, u32, *const u32, u32, u32, *mut *mut c_void, *mut u32, *mut *mut c_void,
) -> i32;
type DCompositionCreateDeviceFn = unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
type StretchDiBitsFn = unsafe extern "system" fn(
    *mut c_void, i32, i32, i32, i32, i32, i32, i32, i32, *const c_void, *const BitmapInfo, u32, u32,
) -> i32;

struct Win32GfxProcs {
    create_dxgi_factory1: Option<CreateDxgiFactory1Fn>,
    d3d11_create_device: Option<D3d11CreateDeviceFn>,
    dcomp_create_device: Option<DCompositionCreateDeviceFn>,
    stretch_di_bits: Option<StretchDiBitsFn>,
}

fn load_proc(dll: &str, symbol: &[u8]) -> Option<*const c_void> {
    let wide: Vec<u16> = dll.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: Loads system DLL strictly from System32 and resolves exported symbol by ASCII name.
    unsafe {
        let module = LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if module.is_null() { return None; }
        let addr = GetProcAddress(module, symbol.as_ptr());
        (!addr.is_null()).then_some(addr)
    }
}

fn procs() -> &'static Win32GfxProcs {
    static PROCS: OnceLock<Win32GfxProcs> = OnceLock::new();
    PROCS.get_or_init(|| unsafe {
        // SAFETY: Each symbol signature matches the documented Win32 DLL export.
        Win32GfxProcs {
            create_dxgi_factory1: load_proc("dxgi.dll", b"CreateDXGIFactory1\0").map(|p| std::mem::transmute::<*const c_void, CreateDxgiFactory1Fn>(p)),
            d3d11_create_device: load_proc("d3d11.dll", b"D3D11CreateDevice\0").map(|p| std::mem::transmute::<*const c_void, D3d11CreateDeviceFn>(p)),
            dcomp_create_device: load_proc("dcomp.dll", b"DCompositionCreateDevice\0").map(|p| std::mem::transmute::<*const c_void, DCompositionCreateDeviceFn>(p)),
            stretch_di_bits: load_proc("gdi32.dll", b"StretchDIBits\0").map(|p| std::mem::transmute::<*const c_void, StretchDiBitsFn>(p)),
        }
    })
}

fn read_adapter_luid(adapter: &ComPtr) -> Option<DxgiAdapterLuid> {
    type GetDesc1Fn = unsafe extern "system" fn(*mut c_void, *mut DxgiAdapterDesc1) -> i32;
    let mut desc = std::mem::MaybeUninit::<DxgiAdapterDesc1>::zeroed();
    // SAFETY: Slot 10 is IDXGIAdapter1::GetDesc1.
    let hr = unsafe { std::mem::transmute::<*const c_void, GetDesc1Fn>(adapter.vtable_fn(10))(adapter.as_ptr(), desc.as_mut_ptr()) };
    if hr < 0 { return None; }
    // SAFETY: `GetDesc1` succeeded and initialized `desc`.
    let d = unsafe { desc.assume_init() };
    Some(DxgiAdapterLuid::new(d.adapter_luid.low_part, d.adapter_luid.high_part))
}

fn adapter_owns_monitor(adapter: &ComPtr, target: *mut c_void) -> bool {
    type EnumOutFn = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
    type OutDescFn = unsafe extern "system" fn(*mut c_void, *mut DxgiOutputDesc) -> i32;
    for out_idx in 0..16u32 {
        let mut raw_out = std::ptr::null_mut();
        // SAFETY: Slot 7 on IDXGIAdapter is EnumOutputs.
        let hr = unsafe { std::mem::transmute::<*const c_void, EnumOutFn>(adapter.vtable_fn(7))(adapter.as_ptr(), out_idx, &mut raw_out) };
        let Some(output) = (hr >= 0).then(|| ComPtr::from_raw(raw_out)).flatten() else { break; };
        let mut desc = std::mem::MaybeUninit::<DxgiOutputDesc>::zeroed();
        // SAFETY: Slot 7 on IDXGIOutput is GetDesc.
        let dhr = unsafe { std::mem::transmute::<*const c_void, OutDescFn>(output.vtable_fn(7))(output.as_ptr(), desc.as_mut_ptr()) };
        // SAFETY: `GetDesc` succeeded and initialized `desc`.
        if dhr >= 0 && unsafe { desc.assume_init() }.monitor == target { return true; }
    }
    false
}

pub fn query_host_adapter_luid_win32(hwnd: Option<usize>) -> Option<DxgiAdapterLuid> {
    let create_factory = procs().create_dxgi_factory1?;
    let mut raw_factory = std::ptr::null_mut();
    // SAFETY: Calls CreateDXGIFactory1 with verified IID_IDXGIFactory1.
    let hr = unsafe { create_factory(&IID_IDXGIFACTORY1, &mut raw_factory) };
    let factory = (hr >= 0).then(|| ComPtr::from_raw(raw_factory)).flatten()?;
    let target_mon = hwnd.and_then(|h| {
        // SAFETY: Resolves the monitor hosting `hwnd`, defaulting to primary.
        let m = unsafe { MonitorFromWindow(h as *mut c_void, MONITOR_DEFAULTTOPRIMARY) };
        (!m.is_null()).then_some(m)
    });
    type EnumAdapters1Fn = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
    let mut first_luid = None;
    for idx in 0..16u32 {
        let mut raw_adapter = std::ptr::null_mut();
        // SAFETY: Slot 12 on IDXGIFactory1 is EnumAdapters1.
        let ahr = unsafe { std::mem::transmute::<*const c_void, EnumAdapters1Fn>(factory.vtable_fn(12))(factory.as_ptr(), idx, &mut raw_adapter) };
        let Some(adapter) = (ahr >= 0).then(|| ComPtr::from_raw(raw_adapter)).flatten() else { break; };
        let luid = read_adapter_luid(&adapter);
        if first_luid.is_none() { first_luid = luid; }
        if let Some(mon) = target_mon && adapter_owns_monitor(&adapter, mon) && luid.is_some() { return luid; }
    }
    first_luid
}

fn find_adapter_by_luid(target: DxgiAdapterLuid) -> Option<ComPtr> {
    if target.is_zero() {
        return None;
    }
    let create_factory = procs().create_dxgi_factory1?;
    let mut raw_factory = std::ptr::null_mut();
    // SAFETY: Calls CreateDXGIFactory1 with verified IID_IDXGIFactory1.
    let hr = unsafe { create_factory(&IID_IDXGIFACTORY1, &mut raw_factory) };
    let factory = (hr >= 0).then(|| ComPtr::from_raw(raw_factory)).flatten()?;
    type EnumAdapters1Fn = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
    for idx in 0..16u32 {
        let mut raw_adapter = std::ptr::null_mut();
        // SAFETY: Slot 12 on IDXGIFactory1 is EnumAdapters1.
        let ahr = unsafe { std::mem::transmute::<*const c_void, EnumAdapters1Fn>(factory.vtable_fn(12))(factory.as_ptr(), idx, &mut raw_adapter) };
        let Some(adapter) = (ahr >= 0).then(|| ComPtr::from_raw(raw_adapter)).flatten() else { break; };
        if read_adapter_luid(&adapter) == Some(target) {
            return Some(adapter);
        }
    }
    None
}

// Field order ensures COM objects drop in reverse dependency order: surface -> visual -> target -> dcomp -> context -> device.
#[derive(Debug)]
pub struct Win32DCompState {
    surface: Option<(u32, u32, ComPtr)>,
    dcomp_visual: Option<ComPtr>,
    _dcomp_target: Option<ComPtr>,
    dcomp_device: Option<ComPtr>,
    context: ComPtr,
    d3d_device1: Option<ComPtr>,
    d3d_device: ComPtr,
}

impl Win32DCompState {
    pub fn create(hwnd: Option<usize>, adapter_luid: Option<DxgiAdapterLuid>) -> Result<Self, String> {
        let create_dev = procs().d3d11_create_device.ok_or_else(|| String::from("d3d11.dll unavailable"))?;
        let matched_adapter = adapter_luid.and_then(find_adapter_by_luid);
        let mut attempts: Vec<(*mut c_void, u32)> = Vec::with_capacity(3);
        if let Some(ref adapter) = matched_adapter {
            attempts.push((adapter.as_ptr(), D3D_DRIVER_TYPE_UNKNOWN));
        }
        attempts.push((std::ptr::null_mut(), D3D_DRIVER_TYPE_HARDWARE));
        attempts.push((std::ptr::null_mut(), D3D_DRIVER_TYPE_WARP));
        let mut last_hr = -1i32;
        let mut created = None;
        for (adapter_ptr, driver) in attempts {
            let (mut raw_dev, mut raw_ctx, mut level) = (std::ptr::null_mut(), std::ptr::null_mut(), 0u32);
            // SAFETY: Initializes a BGRA-capable D3D11 device; RAII ComPtrs prevent leaks on partial failure.
            let hr = unsafe {
                create_dev(
                    adapter_ptr, driver, std::ptr::null_mut(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT, std::ptr::null(), 0,
                    D3D11_SDK_VERSION, &mut raw_dev, &mut level, &mut raw_ctx,
                )
            };
            let dev = ComPtr::from_raw(raw_dev);
            let ctx = ComPtr::from_raw(raw_ctx);
            last_hr = hr;
            if hr >= 0 && let (Some(d3d_device), Some(context)) = (dev, ctx) {
                created = Some((d3d_device, context));
                break;
            }
        }
        let (d3d_device, context) = created.ok_or_else(|| format!("D3D11CreateDevice failed: 0x{last_hr:08x}"))?;
        let d3d_device1 = d3d_device.query_interface(&IID_ID3D11DEVICE1);
        let (dcomp_device, _dcomp_target, dcomp_visual) = init_dcomp_underlay(&d3d_device, hwnd);
        Ok(Self { surface: None, dcomp_visual, _dcomp_target, dcomp_device, context, d3d_device1, d3d_device })
    }
}

struct KeyedMutexGuard<'a> {
    mutex: &'a ComPtr,
    released: bool,
}

impl<'a> KeyedMutexGuard<'a> {
    fn release(mut self) -> Result<(), String> {
        type Release = unsafe extern "system" fn(*mut c_void, u64) -> i32;
        self.released = true;
        // SAFETY: Slot 9 on IDXGIKeyedMutex is ReleaseSync.
        let hr = unsafe { std::mem::transmute::<*const c_void, Release>(self.mutex.vtable_fn(9))(self.mutex.as_ptr(), 0) };
        if hr < 0 { Err(format!("ReleaseSync: 0x{hr:08x}")) } else { Ok(()) }
    }
}

impl Drop for KeyedMutexGuard<'_> {
    fn drop(&mut self) {
        if !self.released {
            type Release = unsafe extern "system" fn(*mut c_void, u64) -> i32;
            // SAFETY: Ensures keyed mutex is always released on unwind or early error return.
            unsafe { let _ = std::mem::transmute::<*const c_void, Release>(self.mutex.vtable_fn(9))(self.mutex.as_ptr(), 0); }
        }
    }
}

struct DCompDrawGuard<'a> {
    surface: &'a ComPtr,
    ended: bool,
}

impl<'a> DCompDrawGuard<'a> {
    fn end(mut self) -> i32 {
        type EndDraw = unsafe extern "system" fn(*mut c_void) -> i32;
        self.ended = true;
        // SAFETY: Slot 4 on IDCompositionSurface is EndDraw.
        unsafe { std::mem::transmute::<*const c_void, EndDraw>(self.surface.vtable_fn(4))(self.surface.as_ptr()) }
    }
}

impl Drop for DCompDrawGuard<'_> {
    fn drop(&mut self) {
        if !self.ended {
            type EndDraw = unsafe extern "system" fn(*mut c_void) -> i32;
            // SAFETY: Guarantees EndDraw runs if painting panics or returns early.
            unsafe { let _ = std::mem::transmute::<*const c_void, EndDraw>(self.surface.vtable_fn(4))(self.surface.as_ptr()); }
        }
    }
}

impl Win32DCompState {
    pub fn open_shared_texture(&mut self, handle: &OwnedDxgiHandle, key: u64) -> Result<bool, String> {
        type OpenFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *const Guid, *mut *mut c_void) -> i32;
        let raw_handle = handle.raw() as usize as *mut c_void;
        let (mut raw_tex, mut hr) = (std::ptr::null_mut(), -1i32);
        if let Some(dev1) = &self.d3d_device1 {
            // SAFETY: Slot 48 on ID3D11Device1 is OpenSharedResource1 (NT shared HANDLE).
            hr = unsafe { std::mem::transmute::<*const c_void, OpenFn>(dev1.vtable_fn(48))(dev1.as_ptr(), raw_handle, &IID_ID3D11TEXTURE2D, &mut raw_tex) };
        }
        if hr < 0 || raw_tex.is_null() {
            raw_tex = std::ptr::null_mut();
            // SAFETY: Slot 28 on ID3D11Device is OpenSharedResource (legacy/test fallback).
            hr = unsafe { std::mem::transmute::<*const c_void, OpenFn>(self.d3d_device.vtable_fn(28))(self.d3d_device.as_ptr(), raw_handle, &IID_ID3D11TEXTURE2D, &mut raw_tex) };
        }
        let tex = (hr >= 0).then(|| ComPtr::from_raw(raw_tex)).flatten()
            .ok_or_else(|| format!("OpenSharedResource1 failed: hr=0x{hr:08x}"))?;
        type GetDesc = unsafe extern "system" fn(*mut c_void, *mut D3d11Texture2dDesc);
        type Acquire = unsafe extern "system" fn(*mut c_void, u64, u32) -> i32;
        type Copy = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32, u32, *mut c_void, u32, *const u32);
        let mut desc = std::mem::MaybeUninit::uninit();
        // SAFETY: ID3D11Texture2D::GetDesc fills the entire descriptor.
        let desc = unsafe {
            std::mem::transmute::<*const c_void, GetDesc>(tex.vtable_fn(10))(tex.as_ptr(), desc.as_mut_ptr());
            desc.assume_init()
        };
        if desc.format != DXGI_FORMAT_B8G8R8A8_UNORM || desc.sample_desc.count != 1 {
            return Err(String::from("unsupported CEF texture format"));
        }
        let mutex = tex.query_interface(&IID_IDXGIKEYEDMUTEX)
            .ok_or_else(|| String::from("missing CEF keyed mutex"))?;
        // SAFETY: IDXGIKeyedMutex slot 8 is AcquireSync; 16ms grace tolerates normal GPU scheduling jitter.
        let acquired = unsafe { std::mem::transmute::<*const c_void, Acquire>(mutex.vtable_fn(8))(mutex.as_ptr(), key, 16) };
        if acquired == WAIT_TIMEOUT_HR {
            return Ok(false);
        }
        if acquired != S_OK {
            return Err(format!("AcquireSync: 0x{acquired:08x}"));
        }
        let guard = KeyedMutexGuard { mutex: &mutex, released: false };
        let result = self.draw(desc.width, desc.height, |context, target, x, y| {
            // SAFETY: CopySubresourceRegion copies mip zero into the BeginDraw atlas at its returned offset.
            unsafe {
                std::mem::transmute::<*const c_void, Copy>(context.vtable_fn(46))(
                    context.as_ptr(), target.as_ptr(), 0, x, y, 0, tex.as_ptr(), 0, std::ptr::null(),
                );
            }
        });
        guard.release()?;
        result.map(|()| true)
    }

    fn draw(&mut self, width: u32, height: u32, paint: impl FnOnce(&ComPtr, &ComPtr, u32, u32)) -> Result<(), String> {
        type CreateSurface = unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32, *mut *mut c_void) -> i32;
        type BeginDraw = unsafe extern "system" fn(*mut c_void, *const WinRect, *const Guid, *mut *mut c_void, *mut [i32; 2]) -> i32;
        type SetContent = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
        let (Some(device), Some(visual)) = (&self.dcomp_device, &self.dcomp_visual) else {
            return Err(String::from("no DComp target"));
        };
        if self.surface.as_ref().is_none_or(|(w, h, _)| (*w, *h) != (width, height)) {
            let mut raw = std::ptr::null_mut();
            // SAFETY: IDCompositionDevice::CreateSurface takes BGRA8 and DXGI_ALPHA_MODE_PREMULTIPLIED.
            let hr = unsafe { std::mem::transmute::<*const c_void, CreateSurface>(device.vtable_fn(8))(
                device.as_ptr(), width, height, DXGI_FORMAT_B8G8R8A8_UNORM, 1, &mut raw,
            ) };
            let surface = (hr >= 0).then(|| ComPtr::from_raw(raw)).flatten()
                .ok_or_else(|| format!("CreateSurface: 0x{hr:08x}"))?;
            // SAFETY: IDCompositionVisual::SetContent retains the surface through later draws.
            let hr = unsafe { std::mem::transmute::<*const c_void, SetContent>(visual.vtable_fn(15))(
                visual.as_ptr(), surface.as_ptr(),
            ) };
            if hr < 0 { return Err(format!("SetContent: 0x{hr:08x}")); }
            self.surface = Some((width, height, surface));
        }
        let Some((_, _, surface)) = &self.surface else { return Err(String::from("missing DComp surface")); };
        let mut raw = std::ptr::null_mut();
        let mut offset = [0i32; 2];
        // SAFETY: BeginDraw returns a temporary IDXGISurface and a POINT relative to its backing texture.
        let hr = unsafe { std::mem::transmute::<*const c_void, BeginDraw>(surface.vtable_fn(3))(
            surface.as_ptr(), std::ptr::null(), &IID_IDXGISURFACE, &mut raw, &mut offset,
        ) };
        if hr < 0 { return Err(format!("BeginDraw: 0x{hr:08x}")); }
        let draw_guard = DCompDrawGuard { surface, ended: false };
        let target = ComPtr::from_raw(raw).and_then(|s| s.query_interface(&IID_ID3D11TEXTURE2D));
        let painted = target.is_some_and(|texture| {
            let [x, y] = offset;
            if x < 0 || y < 0 { return false; }
            paint(&self.context, &texture, x as u32, y as u32);
            true
        });
        let hr = draw_guard.end();
        if !painted || hr < 0 { return Err(format!("DComp draw failed: 0x{hr:08x}")); }
        if !self.commit_dcomp() { return Err(String::from("DComp commit failed")); }
        Ok(())
    }

    pub fn clear_content(&mut self) {
        let Some(visual) = &self.dcomp_visual else { return; };
        type SetContent = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
        // SAFETY: IDCompositionVisual::SetContent(NULL) detaches the previous tab's surface.
        let hr = unsafe { std::mem::transmute::<*const c_void, SetContent>(visual.vtable_fn(15))(
            visual.as_ptr(), std::ptr::null_mut(),
        ) };
        if hr < 0 || !self.commit_dcomp() {
            tracing::warn!(hr, "could not detach CEF visual");
        }
        self.surface = None;
    }

    pub fn apply_clip_and_offset(&self, slot: IntRect, clip: IntRect) {
        let Some(visual) = &self.dcomp_visual else { return; };
        type SetOffsetFn = unsafe extern "system" fn(*mut c_void, f32) -> i32;
        type SetClipRectFn = unsafe extern "system" fn(*mut c_void, *const D2dRectF) -> i32;
        let local_clip = D2dRectF {
            left: (clip.x - slot.x) as f32, top: (clip.y - slot.y) as f32,
            right: (clip.x + clip.width - slot.x) as f32, bottom: (clip.y + clip.height - slot.y) as f32,
        };
        // SAFETY: Slots 4, 6, 14 on IDCompositionVisual are SetOffsetX(f32), SetOffsetY(f32), SetClip(D2D_RECT_F).
        unsafe {
            let _ = std::mem::transmute::<*const c_void, SetOffsetFn>(visual.vtable_fn(4))(visual.as_ptr(), slot.x as f32);
            let _ = std::mem::transmute::<*const c_void, SetOffsetFn>(visual.vtable_fn(6))(visual.as_ptr(), slot.y as f32);
            let _ = std::mem::transmute::<*const c_void, SetClipRectFn>(visual.vtable_fn(14))(visual.as_ptr(), &local_clip);
        }
        self.commit_dcomp();
    }

    fn commit_dcomp(&self) -> bool {
        let Some(dcomp) = &self.dcomp_device else { return false; };
        type CommitFn = unsafe extern "system" fn(*mut c_void) -> i32;
        // SAFETY: Slot 3 on IDCompositionDevice is Commit.
        unsafe { std::mem::transmute::<*const c_void, CommitFn>(dcomp.vtable_fn(3))(dcomp.as_ptr()) >= 0 }
    }

    pub fn upload_bgra_texture(&mut self, pixels: &[u8], width: u32, height: u32, stride: u32) -> bool {
        if width == 0 || height == 0 || stride < width.saturating_mul(4)
            || pixels.len() < (stride as usize).saturating_mul(height as usize)
        { return false; }
        type Update = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *const [u32; 6], *const u8, u32, u32);
        self.draw(width, height, |context, target, x, y| {
            let (Some(x_end), Some(y_end)) = (x.checked_add(width), y.checked_add(height)) else {
                return;
            };
            let bounds = [x, y, 0, x_end, y_end, 1];
            // SAFETY: UpdateSubresource receives a D3D11_BOX and a validated full BGRA frame.
            unsafe {
                std::mem::transmute::<*const c_void, Update>(context.vtable_fn(48))(
                    context.as_ptr(), target.as_ptr(), 0, &bounds, pixels.as_ptr(), stride, 0,
                );
            }
        }).is_ok()
    }
}

fn init_dcomp_underlay(d3d_device: &ComPtr, hwnd: Option<usize>) -> (Option<ComPtr>, Option<ComPtr>, Option<ComPtr>) {
    let Some(create_dcomp) = procs().dcomp_create_device else { return (None, None, None); };
    let Some(dxgi_dev) = d3d_device.query_interface(&IID_IDXGIDEVICE) else { return (None, None, None); };
    let mut raw_dcomp = std::ptr::null_mut();
    // SAFETY: Creates DirectComposition device bound to our BGRA DXGI device.
    let hr = unsafe { create_dcomp(dxgi_dev.as_ptr(), &IID_IDCOMPOSITIONDEVICE, &mut raw_dcomp) };
    let Some(dcomp_dev) = (hr >= 0).then(|| ComPtr::from_raw(raw_dcomp)).flatten() else { return (None, None, None); };
    let Some(raw_hwnd) = hwnd.filter(|&h| h != 0) else { return (Some(dcomp_dev), None, None); };
    type CreateTargetFn = unsafe extern "system" fn(*mut c_void, *mut c_void, i32, *mut *mut c_void) -> i32;
    type CreateVisualFn = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
    type SetRootFn = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
    let (mut raw_target, mut raw_visual) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: Slot 6 on IDCompositionDevice is CreateTargetForHwnd(hwnd, topmost=FALSE).
    let thr = unsafe { std::mem::transmute::<*const c_void, CreateTargetFn>(dcomp_dev.vtable_fn(6))(dcomp_dev.as_ptr(), raw_hwnd as *mut c_void, 0, &mut raw_target) };
    let Some(target) = (thr >= 0).then(|| ComPtr::from_raw(raw_target)).flatten() else {
        tracing::warn!(hr = format_args!("0x{thr:08x}"), "CEF CreateTargetForHwnd(FALSE) failed");
        return (Some(dcomp_dev), None, None);
    };
    // SAFETY: Slot 7 on IDCompositionDevice is CreateVisual.
    let vhr = unsafe { std::mem::transmute::<*const c_void, CreateVisualFn>(dcomp_dev.vtable_fn(7))(dcomp_dev.as_ptr(), &mut raw_visual) };
    let Some(visual) = (vhr >= 0).then(|| ComPtr::from_raw(raw_visual)).flatten() else { return (Some(dcomp_dev), Some(target), None); };
    // SAFETY: Slot 3 on IDCompositionTarget is SetRoot.
    let hr = unsafe { std::mem::transmute::<*const c_void, SetRootFn>(target.vtable_fn(3))(target.as_ptr(), visual.as_ptr()) };
    if hr < 0 { return (Some(dcomp_dev), None, None); }
    (Some(dcomp_dev), Some(target), Some(visual))
}

struct WindowDc {
    hwnd: *mut c_void,
    hdc: *mut c_void,
}

impl WindowDc {
    fn acquire(hwnd: *mut c_void) -> Option<Self> {
        // SAFETY: DCX_CACHE deliberately omits DCX_CLIPCHILDREN for the underlay.
        let mut hdc = unsafe { GetDCEx(hwnd, std::ptr::null_mut(), DCX_CACHE) };
        if hdc.is_null() {
            // SAFETY: fall back to the same host window on the acquiring STA.
            hdc = unsafe { GetDC(hwnd) };
        }
        if hdc.is_null() {
            return None;
        }
        Some(Self { hwnd, hdc })
    }
}

impl Drop for WindowDc {
    fn drop(&mut self) {
        // SAFETY: both GetDCEx and GetDC are paired with ReleaseDC on this thread.
        unsafe {
            let _ = ReleaseDC(self.hwnd, self.hdc);
        }
    }
}

pub fn blit_bgra_gdi(hwnd: usize, slot: IntRect, pixels: &[u8], width: u32, height: u32) -> bool {
    let Some(stretch) = procs().stretch_di_bits else { return false; };
    if hwnd == 0 || width == 0 || height == 0 || pixels.len() < (width as usize).saturating_mul(height as usize).saturating_mul(4) { return false; }
    let bmi = BitmapInfo {
        bmi_header: BitmapInfoHeader {
            bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32, bi_width: width as i32, bi_height: -(height as i32),
            bi_planes: 1, bi_bit_count: 32, bi_compression: 0, bi_size_image: 0,
            bi_x_pels_per_meter: 0, bi_y_pels_per_meter: 0, bi_clr_used: 0, bi_clr_important: 0,
        },
        bmi_colors: [0],
    };
    let Some(dc) = WindowDc::acquire(hwnd as *mut c_void) else {
        return false;
    };
    // SAFETY: the DC, checked top-down BGRA8 pixel buffer and bitmap info outlive the blit.
    unsafe {
        stretch(
            dc.hdc, slot.x, slot.y, slot.width.max(1), slot.height.max(1),
            0, 0, width as i32, height as i32, pixels.as_ptr().cast(), &bmi, DIB_RGB_COLORS, SRCCOPY,
        ) > 0
    }
}

#[cfg(test)]
#[path = "underlay_dcomp_win32_tests.rs"]
mod tests;
