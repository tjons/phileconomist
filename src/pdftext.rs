//! Text from PDFs, by way of `pdftotext` from poppler-utils.
//!
//! The reports this project reads are tables exported from spreadsheets.
//! `pdftotext -layout` keeps each table row on one line with its columns in
//! place, which is what the parsers work from. Extraction happens when a
//! report is fetched; what is stored and parsed is the text, so the parsers
//! and their tests never need poppler.

use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// The text of a PDF, laid out as on the page, with a form feed between pages.
pub fn layout(pdf: &[u8]) -> Result<String> {
    if !pdf.starts_with(b"%PDF") {
        bail!("this is not a PDF (it does not start with %PDF)");
    }
    let mut child = Command::new("pdftotext")
        .args(["-layout", "-enc", "UTF-8", "-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting pdftotext; it comes with poppler-utils, which must be installed")?;
    // Feed the document from another thread: pdftotext may start writing
    // before it has read everything, and neither side should wait on a full pipe.
    let mut stdin = child.stdin.take().context("pdftotext has no input")?;
    let bytes = pdf.to_vec();
    let feeder = std::thread::spawn(move || stdin.write_all(&bytes));
    let output = child.wait_with_output().context("running pdftotext")?;
    let _ = feeder.join();
    if !output.status.success() {
        bail!("pdftotext failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    if text.trim().is_empty() {
        bail!("pdftotext found no text; the PDF may be a scan");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn something_that_is_not_a_pdf_is_refused_before_poppler_is_asked() {
        let err = layout(b"<html>Request Rejected</html>").unwrap_err();
        assert!(err.to_string().contains("not a PDF"), "{err}");
        assert!(layout(b"").is_err());
    }
}
