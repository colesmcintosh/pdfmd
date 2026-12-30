#![no_main]

use libfuzzer_sys::fuzz_target;
use pdfmd::{convert_pdf_to_markdown, ConvertOptions};

fuzz_target!(|data: &[u8]| {
    let _ = convert_pdf_to_markdown(data, &ConvertOptions::default());
});
