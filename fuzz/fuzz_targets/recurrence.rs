#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| recupero_caldav::fuzz::recurrence(data));
