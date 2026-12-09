#![no_main]

use dopesheet::DocId;
use dopesheet::gltf::{
    GltfImportLimits, NoExternalBuffers, export_gltf_json, import_gltf_json_with_resolver,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() > 256 * 1024 {
        return;
    }
    let Ok(json) = std::str::from_utf8(data) else {
        return;
    };
    let limits = GltfImportLimits {
        max_buffer_bytes: 256 * 1024,
        max_keyframes: 4_096,
        max_channels: 128,
    };
    if let Ok((doc, report)) =
        import_gltf_json_with_resolver(json, DocId(1), &NoExternalBuffers, limits)
    {
        let _ = export_gltf_json(&doc, &report.metadata);
    }
});
