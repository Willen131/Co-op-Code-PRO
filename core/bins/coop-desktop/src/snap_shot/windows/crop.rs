//! Crop the in-memory window PNG without ever persisting pixels outside the selection.
use super::*;
use std::{os::windows::ffi::OsStrExt, ptr};

#[repr(C)]
struct Startup {
    version: u32,
    debug: usize,
    background: i32,
    codecs: i32,
}
#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);
const PNG: Guid = Guid(
    0x557cf406,
    0x1a04,
    0x11d3,
    [0x9a, 0x73, 0, 0, 0xf8, 0x1e, 0xf3, 0x2e],
);
#[link(name = "gdiplus")]
unsafe extern "system" {
    fn GdiplusStartup(token: *mut usize, input: *const Startup, output: *mut u8) -> i32;
    fn GdiplusShutdown(token: usize);
    fn GdipLoadImageFromStream(stream: usize, image: *mut usize) -> i32;
    fn GdipCloneBitmapAreaI(
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        format: i32,
        source: usize,
        result: *mut usize,
    ) -> i32;
    fn GdipSaveImageToFile(
        image: usize,
        name: *const u16,
        clsid: *const Guid,
        params: *const u8,
    ) -> i32;
    fn GdipDisposeImage(image: usize) -> i32;
}
#[link(name = "shlwapi")]
unsafe extern "system" {
    fn SHCreateMemStream(bytes: *const u8, n: u32) -> usize;
    fn IUnknown_AtomicRelease(stream: *mut usize);
}
#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *mut std::ffi::c_void, flags: u32) -> i32;
    fn CoUninitialize();
}

pub(in crate::snap_shot) fn crop(
    data: &[u8],
    rect: CaptureRect,
    path: &Path,
) -> Result<(), String> {
    let size = u32::try_from(data.len()).map_err(|e| e.to_string())?;
    let filename = path
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    let startup = Startup {
        version: 1,
        debug: 0,
        background: 0,
        codecs: 0,
    };
    let (mut token, mut image, mut selected) = (0, 0, 0);
    // SAFETY: the source bytes, stream, and UTF-16 path outlive both GDI+ images.
    // Release all handles in reverse dependency order, including on a failed call.
    let ok = unsafe {
        let com = CoInitializeEx(ptr::null_mut(), 0);
        if com < 0 && com != 0x80010106u32 as i32 {
            return Err("Cannot initialize image codec".into());
        }
        let mut stream = SHCreateMemStream(data.as_ptr(), size);
        let initialized = stream != 0 && GdiplusStartup(&mut token, &startup, ptr::null_mut()) == 0;
        let saved = initialized
            && GdipLoadImageFromStream(stream, &mut image) == 0
            && GdipCloneBitmapAreaI(
                rect.x,
                rect.y,
                rect.width as i32,
                rect.height as i32,
                0x26200a,
                image,
                &mut selected,
            ) == 0
            && GdipSaveImageToFile(selected, filename.as_ptr(), &PNG, ptr::null()) == 0;
        if selected != 0 {
            GdipDisposeImage(selected);
        }
        if image != 0 {
            GdipDisposeImage(image);
        }
        if initialized {
            GdiplusShutdown(token);
        }
        if stream != 0 {
            IUnknown_AtomicRelease(&mut stream);
        }
        if com >= 0 {
            CoUninitialize();
        }
        saved
    };
    if !ok {
        return Err("Failed to encode the requested snapshot region".into());
    }
    Ok(())
}
