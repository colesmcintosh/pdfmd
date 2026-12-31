#![no_main]

use libfuzzer_sys::fuzz_target;
use pdfmd::{convert_pdf_to_markdown, ConvertOptions};

fuzz_target!(|data: &[u8]| {
    let opts = ConvertOptions {
        include_page_breaks: true,
        image_dir: Some("fuzz-images"),
        ..ConvertOptions::default()
    };
    let _ = convert_pdf_to_markdown(data, &opts);
});
