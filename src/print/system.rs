//! Printing on Windows: the system's print dialog, then the pages of a
//! page's picture ([`super::Picture`]) sent to the printer chosen there
//! through GDI. "Microsoft Print to PDF", where Windows has it, is one of the
//! printers the dialog offers.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GlobalFree, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{
    CreateDCW, DeleteDC, GetDeviceCaps, SetBrushOrgEx, SetStretchBltMode, StretchDIBits,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DEVMODEW, DIB_RGB_COLORS, HALFTONE, HDC, HORZRES,
    SRCCOPY, VERTRES,
};
use windows::Win32::Storage::Xps::{AbortDoc, EndDoc, EndPage, StartDocW, StartPage, DOCINFOW};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::UI::Controls::Dialogs::{
    CommDlgExtendedError, PrintDlgW, DEVNAMES, PD_NOPAGENUMS, PD_NOSELECTION,
    PD_USEDEVMODECOPIESANDCOLLATE, PRINTDLGW,
};

use super::{page_slices, Picture};

/// A printer and its settings as the user chose them; it can be sent to
/// another thread, which makes its own device context of it.
#[derive(Debug, Clone)]
pub struct Printer {
    /// The printer's name, NUL-terminated.
    device: Vec<u16>,
    /// Its `DEVMODEW` (with the driver's own part), kept aligned.
    mode: Vec<u64>,
    /// Where the output goes instead of the printer: a file (a test).
    output: Option<Vec<u16>>,
}

impl Printer {
    /// A printer by its name, with its own settings, printing into `output`
    /// instead of where it would print. For the tests.
    pub fn named(name: &str, output: &std::path::Path) -> Printer {
        Printer {
            device: wide(name),
            mode: Vec::new(),
            output: Some(wide(&output.to_string_lossy())),
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Shows the system's print dialog over `owner`: the printer chosen, or
/// `None` if the user cancelled.
pub fn choose(owner: isize) -> Result<Option<Printer>, String> {
    let mut dialog = PRINTDLGW {
        lStructSize: std::mem::size_of::<PRINTDLGW>() as u32,
        hwndOwner: HWND(owner as *mut _),
        Flags: PD_NOPAGENUMS | PD_NOSELECTION | PD_USEDEVMODECOPIESANDCOLLATE,
        nCopies: 1,
        ..Default::default()
    };
    // SAFETY: the structure is filled as the function asks; the handles it
    // gives back are read under their lock and freed below.
    let chosen = unsafe { PrintDlgW(&mut dialog) }.as_bool();
    let result = if chosen {
        unsafe { read_choice(dialog.hDevNames, dialog.hDevMode) }.map(Some)
    } else {
        // SAFETY: no arguments.
        match unsafe { CommDlgExtendedError() }.0 {
            0 => Ok(None),
            code => Err(format!("the print dialog failed (error {code:#x})")),
        }
    };
    for handle in [dialog.hDevNames, dialog.hDevMode] {
        if !handle.is_invalid() {
            // SAFETY: the dialog's own handles, not used after this.
            let _ = unsafe { GlobalFree(Some(handle)) };
        }
    }
    result
}

/// The printer's name out of `DEVNAMES` and a copy of its `DEVMODEW`.
///
/// # Safety
/// The handles are those `PrintDlgW` gave back.
unsafe fn read_choice(names: HGLOBAL, mode: HGLOBAL) -> Result<Printer, String> {
    let device = unsafe {
        let base = GlobalLock(names) as *const u16;
        if base.is_null() {
            return Err("the print dialog gave no printer".into());
        }
        let offset = (*(base as *const DEVNAMES)).wDeviceOffset as usize;
        let start = base.add(offset);
        let mut length = 0;
        while *start.add(length) != 0 && length < 1024 {
            length += 1;
        }
        let mut device = std::slice::from_raw_parts(start, length).to_vec();
        device.push(0);
        let _ = GlobalUnlock(names);
        device
    };
    let mode = unsafe {
        let base = GlobalLock(mode) as *const DEVMODEW;
        if base.is_null() {
            Vec::new()
        } else {
            let size = (*base).dmSize as usize + (*base).dmDriverExtra as usize;
            let mut copy = vec![0u64; size.div_ceil(8)];
            std::ptr::copy_nonoverlapping(base as *const u8, copy.as_mut_ptr() as *mut u8, size);
            let _ = GlobalUnlock(mode);
            copy
        }
    };
    Ok(Printer {
        device,
        mode,
        output: None,
    })
}

/// A device context, deleted when dropped.
struct Context(HDC);

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: made by CreateDCW and used by nobody else.
        let _ = unsafe { DeleteDC(self.0) };
    }
}

/// Prints `picture` as the document `title` on `printer`, each page as wide
/// as the printer's printable area: how many pages were sent. Takes as long
/// as the printer's driver does; best called off the window's thread.
pub fn print(printer: &Printer, title: &str, picture: &Picture) -> Result<usize, String> {
    let mode = (!printer.mode.is_empty()).then_some(printer.mode.as_ptr() as *const DEVMODEW);
    // SAFETY: NUL-terminated name and a whole DEVMODEW, both alive here.
    let dc = unsafe {
        CreateDCW(
            PCWSTR::null(),
            PCWSTR(printer.device.as_ptr()),
            PCWSTR::null(),
            mode,
        )
    };
    if dc.is_invalid() {
        return Err("the printer could not be opened".into());
    }
    let dc = Context(dc);
    // SAFETY: a printer's device context.
    let (width, height) = unsafe {
        (
            GetDeviceCaps(Some(dc.0), HORZRES),
            GetDeviceCaps(Some(dc.0), VERTRES),
        )
    };
    if width <= 0 || height <= 0 {
        return Err("the printer has no printable area".into());
    }
    let rows =
        ((f64::from(picture.width) * f64::from(height) / f64::from(width)).floor() as u32).max(1);
    let slices = page_slices(picture, rows);

    let name = wide(title);
    let info = DOCINFOW {
        cbSize: std::mem::size_of::<DOCINFOW>() as i32,
        lpszDocName: PCWSTR(name.as_ptr()),
        lpszOutput: printer
            .output
            .as_ref()
            .map_or(PCWSTR::null(), |output| PCWSTR(output.as_ptr())),
        ..Default::default()
    };
    // SAFETY: `info` and its strings live through the call.
    if unsafe { StartDocW(dc.0, &info) } <= 0 {
        return Err("the printer did not take the document".into());
    }
    // SAFETY (the block): GDI calls on the context made above, with
    // pictures that live through each call.
    let sent = unsafe {
        SetStretchBltMode(dc.0, HALFTONE);
        let _ = SetBrushOrgEx(dc.0, 0, 0, None);
        let mut sent = Ok(());
        for (top, rows) in &slices {
            let bgra = bgra_rows(picture, *top, *rows);
            let header = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: picture.width as i32,
                // Top-down.
                biHeight: -(*rows as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };
            let bitmap = BITMAPINFO {
                bmiHeader: header,
                ..Default::default()
            };
            let drawn =
                (f64::from(*rows) * f64::from(width) / f64::from(picture.width)).round() as i32;
            let ok = StartPage(dc.0) > 0
                && StretchDIBits(
                    dc.0,
                    0,
                    0,
                    width,
                    drawn.min(height),
                    0,
                    0,
                    picture.width as i32,
                    *rows as i32,
                    Some(bgra.as_ptr() as *const _),
                    &bitmap,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                ) != 0
                && EndPage(dc.0) > 0;
            if !ok {
                sent = Err("the printer refused a page".to_string());
                break;
            }
        }
        sent
    };
    match sent {
        Ok(()) if unsafe { EndDoc(dc.0) } > 0 => Ok(slices.len()),
        Ok(()) => Err("the printer did not finish the document".into()),
        Err(err) => {
            // SAFETY: a document was started on it.
            unsafe { AbortDoc(dc.0) };
            Err(err)
        }
    }
}

/// Rows of the picture as GDI takes them: blue, green, red, unused; alpha
/// put over white.
fn bgra_rows(picture: &Picture, top: u32, rows: u32) -> Vec<u8> {
    picture
        .rgb_rows(top, rows)
        .as_chunks::<3>()
        .0
        .iter()
        .flat_map(|rgb| [rgb[2], rgb[1], rgb[0], 0])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_go_in_the_order_gdi_reads() {
        let mut picture = Picture::new(1, 1);
        picture.rgba = vec![10, 20, 30, 255];
        assert_eq!(bgra_rows(&picture, 0, 1), vec![30, 20, 10, 0]);
    }

    /// The whole way through a printer's driver, where Windows has its own
    /// printer to PDF (the CI's runners do): the file it writes is a PDF.
    #[test]
    fn a_picture_printed_to_pdf_makes_a_file() {
        let printers = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "Get-Printer | Select-Object -ExpandProperty Name",
            ])
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default();
        const PDF: &str = "Microsoft Print to PDF";
        if !printers.lines().any(|line| line.trim() == PDF) {
            eprintln!("no \"{PDF}\" printer here: not tried");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("page.pdf");
        let mut picture = Picture::new(200, 900);
        for pixel in picture.rgba.as_chunks_mut::<4>().0.iter_mut().step_by(7) {
            pixel.copy_from_slice(&[0, 0, 0, 255]);
        }
        let pages = print(&Printer::named(PDF, &out), "Velocity test", &picture).unwrap();
        assert!(pages >= 1);
        let file = std::fs::read(&out).unwrap();
        assert!(
            file.starts_with(b"%PDF"),
            "{:?}",
            &file[..file.len().min(16)]
        );
    }
}
