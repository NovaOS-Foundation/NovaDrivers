// SPDX-License-Identifier: MIT
#![no_main]
libfuzzer_sys::fuzz_target!(|d: &[u8]| {
    xhci_fuzz::jouer("descripteurs", d);
});
