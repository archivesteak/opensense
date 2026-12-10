//! Pictures for the boot logo (C#'s `Helpers/Pictures` and MainWindow's picker): choosing a file, and saving a JPEG the
//! firmware can't decode again as one it can; and a picture scaled down the way BitmapIcon scales it.

use std::path::PathBuf;

/// Asks for a GIF or JPEG file, over `owner`; `done` gets its path, or nothing when cancelled. The dialog runs on a
/// thread of its own, so the window keeps drawing; `done` is called on that thread.
pub fn pick_picture(owner: Option<isize>, done: impl FnOnce(Option<PathBuf>) + Send + 'static) {
    std::thread::spawn(move || done(pick(owner)));
}

fn pick(owner: Option<isize>) -> Option<PathBuf> {
    use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOLDERID_Pictures, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FileOpenDialog, IFileOpenDialog, IShellItem,
        KF_FLAG_DEFAULT, SHGetKnownFolderItem, SIGDN_FILESYSPATH,
    };
    use windows_core::w;

    unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_err() {
            return None;
        }
        let picked = (|| -> windows_core::Result<Option<PathBuf>> {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            let types = [COMDLG_FILTERSPEC {
                pszName: w!("*.jpg; *.jpeg; *.gif"),
                pszSpec: w!("*.jpg;*.jpeg;*.gif"),
            }];
            dialog.SetFileTypes(&types)?;
            // Where the C# app's picker started: the Pictures library.
            if let Ok(pictures) = SHGetKnownFolderItem::<IShellItem>(&FOLDERID_Pictures, KF_FLAG_DEFAULT, None) {
                dialog.SetDefaultFolder(&pictures)?;
            }
            dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST)?;
            if let Err(error) = dialog.Show(owner.map(|hwnd| HWND(hwnd as *mut _))) {
                return if error.code() == ERROR_CANCELLED.to_hresult() {
                    Ok(None)
                } else {
                    Err(error)
                };
            }
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = name.to_string();
            CoTaskMemFree(Some(name.0 as *const _));
            Ok(path.ok().map(PathBuf::from))
        })();
        CoUninitialize();
        picked.unwrap_or_else(|error| {
            log::warn!("The picture picker failed: {error}");
            None
        })
    }
}

/// The picture saved again as a JPEG the way Windows' encoder writes one: baseline, 8 bits, YCbCr sampled 4:2:0, turned
/// the way its EXIF orientation says. `None` when Windows can't decode it. Blocks: call off the UI thread.
pub fn to_baseline_jpeg(bytes: &[u8]) -> Option<Vec<u8>> {
    use windows::Foundation::{IPropertyValue, PropertyType, PropertyValue};
    use windows::Graphics::Imaging::{
        BitmapAlphaMode, BitmapDecoder, BitmapEncoder, BitmapPixelFormat, BitmapPropertySet, BitmapTransform,
        BitmapTypedValue, ColorManagementMode, ExifOrientationMode,
    };
    use windows::Storage::Streams::InMemoryRandomAccessStream;
    use windows_core::{HSTRING, Interface};

    let convert = || -> windows_core::Result<Vec<u8>> {
        let decoder = BitmapDecoder::CreateAsync(&stream_of(bytes)?)?.join()?;
        let bitmap = decoder
            .GetSoftwareBitmapTransformedAsync(
                BitmapPixelFormat::Bgra8,
                BitmapAlphaMode::Ignore,
                &BitmapTransform::new()?,
                ExifOrientationMode::RespectExifOrientation,
                ColorManagementMode::ColorManageToSRgb,
            )?
            .join()?;

        let output = InMemoryRandomAccessStream::new()?;
        let quality = BitmapPropertySet::new()?;
        let value: IPropertyValue = PropertyValue::CreateSingle(0.95)?.cast()?;
        quality.Insert(
            &HSTRING::from("ImageQuality"),
            &BitmapTypedValue::Create(&value, PropertyType::Single)?,
        )?;
        let encoder =
            BitmapEncoder::CreateWithEncodingOptionsAsync(BitmapEncoder::JpegEncoderId()?, &output, &quality)?
                .join()?;
        encoder.SetSoftwareBitmap(&bitmap)?;
        encoder.FlushAsync()?.join()?;
        bytes_of(&output)
    };
    convert()
        .map_err(|error| log::warn!("Windows couldn't save the picture again as a JPEG: {error}"))
        .ok()
}

/// `bytes` (a square picture) as a PNG `size` pixels square, scaled with Windows' cubic filter: drawn at that size it
/// looks as WinUI's BitmapIcon draws a picture (compared on screen; Fant blurs it), where an Image samples the full-size
/// one and thin lines fade. `None` when Windows can't decode it. Blocks: call off the UI thread.
pub fn scaled_png(bytes: &[u8], size: u32) -> Option<Vec<u8>> {
    use windows::Graphics::Imaging::{
        BitmapAlphaMode, BitmapDecoder, BitmapEncoder, BitmapInterpolationMode, BitmapPixelFormat, BitmapTransform,
        ColorManagementMode, ExifOrientationMode, SoftwareBitmap,
    };
    use windows::Storage::Streams::InMemoryRandomAccessStream;

    let convert = || -> windows_core::Result<Vec<u8>> {
        let decoder = BitmapDecoder::CreateAsync(&stream_of(bytes)?)?.join()?;
        let transform = BitmapTransform::new()?;
        transform.SetScaledWidth(size)?;
        transform.SetScaledHeight(size)?;
        transform.SetInterpolationMode(BitmapInterpolationMode::Cubic)?;
        // Scaled premultiplied, so transparent pixels lend the edges no colour; PNG stores it straight.
        let bitmap = decoder
            .GetSoftwareBitmapTransformedAsync(
                BitmapPixelFormat::Bgra8,
                BitmapAlphaMode::Premultiplied,
                &transform,
                ExifOrientationMode::IgnoreExifOrientation,
                ColorManagementMode::DoNotColorManage,
            )?
            .join()?;
        let bitmap = SoftwareBitmap::ConvertWithAlpha(&bitmap, BitmapPixelFormat::Bgra8, BitmapAlphaMode::Straight)?;
        let output = InMemoryRandomAccessStream::new()?;
        let encoder = BitmapEncoder::CreateAsync(BitmapEncoder::PngEncoderId()?, &output)?.join()?;
        encoder.SetSoftwareBitmap(&bitmap)?;
        encoder.FlushAsync()?.join()?;
        bytes_of(&output)
    };
    convert()
        .map_err(|error| log::warn!("Windows couldn't scale the picture: {error}"))
        .ok()
}

fn stream_of(bytes: &[u8]) -> windows_core::Result<windows::Storage::Streams::InMemoryRandomAccessStream> {
    use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&stream)?;
    writer.WriteBytes(bytes)?;
    writer.StoreAsync()?.join()?;
    writer.DetachStream()?;
    stream.Seek(0)?;
    Ok(stream)
}

fn bytes_of(stream: &windows::Storage::Streams::InMemoryRandomAccessStream) -> windows_core::Result<Vec<u8>> {
    use windows::Storage::Streams::DataReader;
    let size =
        u32::try_from(stream.Size()?).map_err(|_| windows_core::Error::from(windows::Win32::Foundation::E_FAIL))?;
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
    reader.LoadAsync(size)?.join()?;
    let mut result = vec![0u8; size as usize];
    reader.ReadBytes(&mut result)?;
    Ok(result)
}
