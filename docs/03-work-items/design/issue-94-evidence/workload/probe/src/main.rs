fn main() {
    let value = std::hint::black_box(17u32);
    println!("result={}", left::sample(value) + right::sample(value) + 0);
}
