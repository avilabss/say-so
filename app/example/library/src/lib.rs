use std::hint::black_box;

uniffi::setup_scaffolding!();
say_so::uniffi_reexport_scaffolding!();

/// Ends the app in one of the ways in which apps end.
#[uniffi::export]
pub fn crash(how: &str) {
    match how {
        "panic" => reads_behind_the_end(&[]),
        "fault" => reads_nowhere(black_box(16 as *const u32)),
        "overflow" => println!("{}", never_ends(1)),
        "nowhere" => goes_nowhere(),
        "abort" => std::process::abort(),
        _ => {}
    }
}

#[inline(never)]
fn reads_behind_the_end(numbers: &[u32]) {
    println!("{}", numbers[black_box(3)]);
}

#[inline(never)]
fn reads_nowhere(place: *const u32) {
    // SAFETY: none, on purpose
    println!("{}", unsafe { place.read_volatile() });
}

#[allow(unconditional_recursion)]
#[inline(never)]
fn never_ends(n: u64) -> u64 {
    let numbers = black_box([n; 100]);
    never_ends(numbers[5] + 1) + numbers[7]
}

#[inline(never)]
fn goes_nowhere() {
    // SAFETY: none, on purpose
    let nothing: extern "C" fn() = unsafe { std::mem::transmute(black_box(4096_usize)) };
    nothing();
}
