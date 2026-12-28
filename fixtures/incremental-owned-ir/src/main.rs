fn compute(x: i32) -> i32 {
    x.wrapping_add(4)
}

fn result() -> i32 {
    compute(17)
}

fn main() {
    std::process::exit(result());
}
