#![no_main]

use libfuzzer_sys::fuzz_target;
use mockforge_core::validation::decode_descriptor_set;

fuzz_target!(|data: &[u8]| {
    // Try to decode the fuzz input as a protobuf file descriptor set
    // File descriptor sets are binary protobuf messages that describe
    // the structure of other protobuf messages
    //
    // Decoded as MockForge decodes one, through `decode_descriptor_set`: the
    // library that reads it panics on some malformed sets (#1820), and
    // MockForge refuses the set instead. Should never panic.
    let _ = decode_descriptor_set(data);
});
