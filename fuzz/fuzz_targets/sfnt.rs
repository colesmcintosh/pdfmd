#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    pdfmd::fuzz_api::sfnt_gid_to_unicode(data);
});
