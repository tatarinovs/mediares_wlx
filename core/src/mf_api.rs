//! Late-bound Media Foundation exports. The host can load WLX/WDX even on Windows editions
//! without the Media Feature Pack. COM interface methods are called through their vtables.

use std::ffi::c_void;
use std::sync::OnceLock;
use windows::core::{s, w, Error, Interface, Result, GUID, HRESULT, PCSTR, PCWSTR};
use windows::Win32::Foundation::{E_POINTER, FARPROC, HMODULE};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFByteStream, IMFDXGIDeviceManager, IMFMediaBuffer,
    IMFMediaSource, IMFMediaType, IMFSample, IMFSourceReader, IMFSourceResolver, MFT_ENUM_FLAG,
    MFT_REGISTER_TYPE_INFO,
};
use windows::Win32::System::Com::IStream;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

struct Library(OnceLock<Result<usize>>);

impl Library {
    fn resolve(&self, dll: PCWSTR, symbol: PCSTR) -> Result<FARPROC> {
        // Keep one reference for the plugin lifetime so cached entry points stay valid.
        let module = self
            .0
            .get_or_init(|| unsafe {
                LoadLibraryExW(dll, None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                    .map(|module| module.0 as usize)
            })
            .clone()?;
        unsafe { GetProcAddress(HMODULE(module as _), symbol) }
            .map(Some)
            .ok_or_else(Error::from_thread)
    }
}

static PLATFORM: Library = Library(OnceLock::new());
static READER: Library = Library(OnceLock::new());

macro_rules! export {
    ($lib:ident, $dll:literal, $name:literal, ($($arg:ty),*)) => {{
        type Function = unsafe extern "system" fn($($arg),*) -> HRESULT;
        static FUNCTION: OnceLock<Result<Function>> = OnceLock::new();
        FUNCTION.get_or_init(|| {
            let proc = $lib.resolve(w!($dll), s!($name))?;
            // The signature at each call site matches the named Windows SDK export.
            Ok(unsafe { std::mem::transmute::<FARPROC, Function>(proc) })
        }).clone()?
    }};
}

macro_rules! platform {
    ($name:literal, $args:tt) => {
        export!(PLATFORM, "mfplat.dll", $name, $args)
    };
}

type Out<T> = *mut Option<T>;

fn interface<T: Interface>(call: impl FnOnce(Out<T>) -> HRESULT) -> Result<T> {
    let mut value = None;
    call(&mut value).ok()?;
    value.ok_or_else(|| E_POINTER.into())
}

pub(crate) fn startup(version: u32, flags: u32) -> Result<()> {
    let call = platform!("MFStartup", (u32, u32));
    unsafe { call(version, flags).ok() }
}

pub fn attributes(size: u32) -> Result<IMFAttributes> {
    let call = platform!("MFCreateAttributes", (Out<IMFAttributes>, u32));
    interface(|out| unsafe { call(out, size) })
}

pub fn dxgi_device_manager(token: &mut u32) -> Result<IMFDXGIDeviceManager> {
    let call = platform!(
        "MFCreateDXGIDeviceManager",
        (*mut u32, Out<IMFDXGIDeviceManager>)
    );
    interface(|out| unsafe { call(token, out) })
}

pub(crate) fn byte_stream(stream: &IStream) -> Result<IMFByteStream> {
    let call = platform!(
        "MFCreateMFByteStreamOnStream",
        (*mut c_void, Out<IMFByteStream>)
    );
    interface(|out| unsafe { call(stream.as_raw(), out) })
}

pub(crate) fn media_type() -> Result<IMFMediaType> {
    let call = platform!("MFCreateMediaType", (Out<IMFMediaType>));
    interface(|out| unsafe { call(out) })
}

pub(crate) fn sample() -> Result<IMFSample> {
    let call = platform!("MFCreateSample", (Out<IMFSample>));
    interface(|out| unsafe { call(out) })
}

pub(crate) fn memory_buffer(size: u32) -> Result<IMFMediaBuffer> {
    let call = platform!("MFCreateMemoryBuffer", (u32, Out<IMFMediaBuffer>));
    interface(|out| unsafe { call(size, out) })
}

pub(crate) fn source_resolver() -> Result<IMFSourceResolver> {
    let call = platform!("MFCreateSourceResolver", (Out<IMFSourceResolver>));
    interface(|out| unsafe { call(out) })
}

pub(crate) unsafe fn reader_from_url(
    url: PCWSTR,
    attrs: &IMFAttributes,
) -> Result<IMFSourceReader> {
    let call = export!(
        READER,
        "mfreadwrite.dll",
        "MFCreateSourceReaderFromURL",
        (PCWSTR, *mut c_void, Out<IMFSourceReader>)
    );
    interface(|out| call(url, attrs.as_raw(), out))
}

pub(crate) fn reader_from_source(
    source: &IMFMediaSource,
    attrs: &IMFAttributes,
) -> Result<IMFSourceReader> {
    let call = export!(
        READER,
        "mfreadwrite.dll",
        "MFCreateSourceReaderFromMediaSource",
        (*mut c_void, *mut c_void, Out<IMFSourceReader>)
    );
    interface(|out| unsafe { call(source.as_raw(), attrs.as_raw(), out) })
}

pub(crate) fn enum_transforms(
    category: GUID,
    flags: MFT_ENUM_FLAG,
    input: &MFT_REGISTER_TYPE_INFO,
    array: &mut *mut Option<IMFActivate>,
    count: &mut u32,
) -> Result<()> {
    let call = platform!(
        "MFTEnumEx",
        (
            GUID,
            u32,
            *const MFT_REGISTER_TYPE_INFO,
            *const MFT_REGISTER_TYPE_INFO,
            *mut *mut Option<IMFActivate>,
            *mut u32
        )
    );
    unsafe {
        call(
            category,
            flags.0 as u32,
            input,
            std::ptr::null(),
            array,
            count,
        )
        .ok()
    }
}
