pub fn sample(value: u32) -> u64 {
    kernel::mix_word::<u32>(u64::from(value)).wrapping_add(1)
}
