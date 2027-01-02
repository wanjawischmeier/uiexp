//! How much the windows may keep together. renderd counts that itself: its memory is locked, so
//! the kernel can't help by swapping.

const DEFAULT_MB: usize = 512;

pub struct Budget {
    pub limit: usize, // bytes
}

impl Budget {
    /// `RENDERD_MEMORY_BUDGET_MB` replaces the default.
    pub fn from_env() -> Budget {
        let mb = std::env::var("RENDERD_MEMORY_BUDGET_MB").ok().and_then(|v| v.parse::<usize>().ok());
        Budget { limit: mb.unwrap_or(DEFAULT_MB).saturating_mul(1 << 20) }
    }

    /// `total` is what is kept now, `layouts` what could be dropped, in this order. Returns how
    /// many of those have to go, and whether that is not enough.
    pub fn fit(&self, mut total: usize, layouts: impl Iterator<Item = usize>) -> (usize, bool) {
        let mut dropped = 0;
        for bytes in layouts {
            if total <= self.limit {
                break;
            }
            total = total.saturating_sub(bytes);
            dropped += 1;
        }
        (dropped, total > self.limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_little_as_possible_is_dropped() {
        let budget = Budget { limit: 100 };
        let layouts = || [30, 20, 10].into_iter();
        assert_eq!(budget.fit(100, layouts()), (0, false));
        assert_eq!(budget.fit(101, layouts()), (1, false));
        assert_eq!(budget.fit(150, layouts()), (2, false));
        assert_eq!(budget.fit(161, layouts()), (3, true));
    }
}
