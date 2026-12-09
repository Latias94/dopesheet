#![no_main]

use dopesheet::DocId;
use dopesheet::otio::{export_otio_bundle, export_otio_json, import_otio_bundle, import_otio_json};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() > 256 * 1024 {
        return;
    }
    let Ok(json) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok((doc, _)) = import_otio_json(json, DocId(1)) {
        let _ = export_otio_json(&doc);
    }
    if let Ok((bundle, _)) = import_otio_bundle(json) {
        let _ = export_otio_bundle(&bundle);
    }
});
