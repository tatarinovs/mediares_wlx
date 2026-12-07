//! TC can call us with SSE exceptions enabled. Native decoders expect them masked.

pub(crate) struct Scope {
    saved: u32,
    // The saved environment belongs to the calling thread.
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl Scope {
    pub(crate) fn new() -> Self {
        let saved = read();
        unsafe { write(saved | 0x1f80) };
        Self {
            saved,
            _thread: std::marker::PhantomData,
        }
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        unsafe { write(self.saved) };
    }
}

fn read() -> u32 {
    let mut value = 0;
    unsafe {
        std::arch::asm!("stmxcsr [{}]", in(reg) &mut value, options(nostack, preserves_flags));
    }
    value
}

unsafe fn write(value: u32) {
    std::arch::asm!("ldmxcsr [{}]", in(reg) &value, options(nostack, preserves_flags));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_host_environment_after_nested_scope_and_unwind() {
        let _restore = Scope {
            saved: read(),
            _thread: std::marker::PhantomData,
        };
        unsafe { write(0x1900) };
        let result = std::panic::catch_unwind(|| {
            let _scope = Scope::new();
            assert_eq!(read(), 0x1f80);
            {
                let _nested = Scope::new();
                let value = f64::MAX;
                let result: isize;
                unsafe {
                    std::arch::asm!("cvttsd2si {result}, {value}",
                        result = out(reg) result, value = in(xmm_reg) value,
                        options(nostack));
                }
                assert_eq!(result, isize::MIN);
            }
            assert_eq!(read(), 0x1f80);
            panic!("exercise restoration");
        });
        assert!(result.is_err());
        assert_eq!(read(), 0x1900);
    }
}
