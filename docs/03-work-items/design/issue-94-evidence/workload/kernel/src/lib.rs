#[inline(never)]
pub fn mix_word<T>(value: u64) -> u64 {
    value ^ std::mem::size_of::<T>() as u64
}
