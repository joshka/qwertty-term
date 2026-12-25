//! Snapshot emission. A page can straddle the history/active boundary,
//! so keep the original lengths even after flattening the grid for comparison.
use super::kitty::{Plan, Stage};
use super::{Error, Result, Row, Screen, State, continuation, grid, record};

fn page(out: &mut Vec<u8>, rows: &[Row]) -> Result<()> {
    let cols = rows.first().ok_or(Error::Invalid("empty page"))?.cols;
    record::write(out, 3, &grid::encode(rows, cols)?)
}

impl Screen {
    pub(super) fn active_start(&self) -> usize {
        self.history.iter().map(|&n| usize::from(n)).sum()
    }

    fn write_screen(&self, out: &mut Vec<u8>) -> Result<()> {
        record::write(out, 2, &self.header.encode()?)?;
        let mut start = self.active_start();
        for &n in &self.active {
            let end = start + usize::from(n);
            page(out, &self.rows[start..end])?;
            start = end;
        }
        if let Some(payload) = self.graphics.storage()? {
            record::write(out, 8, &payload)?;
        }
        Ok(())
    }

    fn write_history(&self, out: &mut Vec<u8>, plan: &Plan<'_>) -> Result<()> {
        let count =
            u32::try_from(self.history.len()).map_err(|_| Error::Invalid("history pages"))?;
        let mut header = [0; 6];
        header[..2].copy_from_slice(&self.header.key.to_le_bytes());
        header[2..].copy_from_slice(&count.to_le_bytes());
        record::write(out, 4, &header)?;
        let mut end = self.active_start();
        for (i, &n) in self.history.iter().enumerate() {
            let start = end - usize::from(n);
            page(out, &self.rows[start..end])?;
            if let Some(payload) = self.graphics.placements(i)? {
                record::write(out, 10, &payload)?;
            }
            plan.write(out, Stage::History(i))?;
            end = start;
        }
        Ok(())
    }
}

impl State {
    pub(super) fn check_layout(&self) -> Result<()> {
        if self.screens.len() != usize::from(self.header.screen_count)
            || !(1..=2).contains(&self.header.screen_count)
            || self.header.active >= self.header.screen_count
        {
            return Err(Error::Invalid("screen count"));
        }
        for (i, s) in self.screens.iter().enumerate() {
            let active: usize = s.active.iter().map(|&n| usize::from(n)).sum();
            if usize::from(s.header.key) != i
                || s.active.len() != usize::from(s.header.page_count)
                || active < usize::from(self.header.rows)
                || s.active_start() + active != s.rows.len()
            {
                return Err(Error::Invalid("screen page layout"));
            }
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = vec![];
        self.append_to(&mut out)?;
        Ok(out)
    }

    /// Append one snapshot, rolling back to the original length on error.
    pub fn append_to(&self, out: &mut Vec<u8>) -> Result<()> {
        let start = out.len();
        if let Err(e) = self.write(out) {
            out.truncate(start);
            return Err(e);
        }
        Ok(())
    }

    fn write(&self, out: &mut Vec<u8>) -> Result<()> {
        self.check_layout()?;
        continuation::validate(&self.continuation)?;
        out.extend(record::ENVELOPE);
        record::write(out, 1, &self.header.encode()?)?;
        for s in &self.screens {
            s.write_screen(out)?;
        }
        continuation::encode(out, &self.continuation)?;
        record::write(out, 5, &[])?;
        let plans: Vec<_> = self
            .screens
            .iter()
            .map(|s| Plan::new(&s.graphics, &s.active, self.header.rows))
            .collect();
        let active = usize::from(self.header.active);
        let other = plans.get(1 - active);
        plans[active].write(out, Stage::Viewport)?;
        for (screen, plan) in self.screens.iter().zip(&plans) {
            screen.write_history(out, plan)?;
        }
        if let Some(plan) = other {
            plan.write(out, Stage::Viewport)?;
        }
        plans[active].write(out, Stage::Remaining)?;
        if let Some(plan) = other {
            plan.write(out, Stage::Remaining)?;
        }
        record::write(out, 6, &[])
    }
}
