//! CPU capabilities shared by the owned Rust frontend and execution lanes.

macro_rules! features {
    ($($variant:ident, $name:literal, $leaf:literal, $register:literal, $bit:literal, $xcr0:literal;)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        pub enum X86Feature { $($variant),* }

        impl X86Feature {
            pub(crate) fn named(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(Self::$variant),)*
                    _ => None,
                }
            }

            // CPUID leaf, output register (EAX, EBX, ECX, EDX), bit mask,
            // and the extended state the OS must enable before use.
            pub(crate) fn requirements(self) -> (u32, usize, u32, u64) {
                match self {
                    $(Self::$variant => ($leaf, $register, 1 << $bit, $xcr0),)*
                }
            }
        }
    };
}

features! {
    Sse, "sse", 1, 3, 25, 0;
    Sse2, "sse2", 1, 3, 26, 0;
    Sse3, "sse3", 1, 2, 0, 0;
    Ssse3, "ssse3", 1, 2, 9, 0;
    Sse41, "sse4.1", 1, 2, 19, 0;
    Sse42, "sse4.2", 1, 2, 20, 0;
    Pclmulqdq, "pclmulqdq", 1, 2, 1, 0;
    Popcnt, "popcnt", 1, 2, 23, 0;
    Aes, "aes", 1, 2, 25, 0;
    Avx, "avx", 1, 2, 28, 0x6;
    Avx2, "avx2", 7, 1, 5, 0x6;
    Avx512f, "avx512f", 7, 1, 16, 0xe6;
    Avx512bw, "avx512bw", 7, 1, 30, 0xe6;
    Fma, "fma", 1, 2, 12, 0x6;
    Bmi1, "bmi1", 7, 1, 3, 0;
    Bmi2, "bmi2", 7, 1, 8, 0;
}

pub(crate) const OSXSAVE: u32 = 1 << 27;

impl X86Feature {
    pub(crate) fn detected(self) -> bool {
        #[cfg(target_arch = "x86")]
        use std::arch::x86 as arch;
        #[cfg(target_arch = "x86_64")]
        use std::arch::x86_64 as arch;
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            let (leaf, register, mask, state) = self.requirements();
            if arch::__cpuid(0).eax < leaf {
                return false;
            }
            let bits = arch::__cpuid_count(leaf, 0);
            if [bits.eax, bits.ebx, bits.ecx, bits.edx][register] & mask == 0 {
                return false;
            }
            state == 0
                || (arch::__cpuid(1).ecx & OSXSAVE != 0
                    // SAFETY: OSXSAVE permits XGETBV, and XCR0 is register zero.
                    && unsafe { arch::_xgetbv(0) } & state == state)
        }
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
        {
            false
        }
    }
}
