//! Capability table: the software enforcement boundary on an M-mode-only MCU.
//! No MMU / no user mode on ESP32-C3, so every hardware access must be gated
//! through a capability handle with a single owner and explicit permissions.

// Full device vocabulary for the upcoming capability-based device broker.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Resource {
    Gpio(u8),
    Uart(u8),
    I2c(u8),
    Pwm(u8),
    Adc(u8),
    Rmt(u8), // WS2812 / pulse train channel
    Ir(u8),  // NEC infrared with 38 kHz carrier
}

#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Perm {
    Read = 1,
    Write = 2,
    Configure = 4,
}

#[derive(Clone, Copy, Debug)]
pub struct Capability {
    pub id: u16,
    pub resource: Resource,
    pub owner: u8,
    pub perms: u8,
    pub rate: u8,
    pub parent: u16, // 0 for root grant, else the delegating capability id
    pub revoked: bool,
}

pub const MAX_CAPS: usize = 16;

pub struct CapTable {
    caps: [Option<Capability>; MAX_CAPS],
    next_id: u16,
}

impl CapTable {
    pub const fn new() -> Self {
        Self {
            caps: [None; MAX_CAPS],
            next_id: 1,
        }
    }

    /// Grant exclusive ownership of a resource to one task.
    pub fn grant(&mut self, resource: Resource, owner: u8, perms: u8) -> Option<u16> {
        if self.has_active_resource(resource) {
            return None; // already owned
        }
        let idx = self.caps.iter().position(|c| c.is_none())?;
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.caps[idx] = Some(Capability {
            id,
            resource,
            owner,
            perms,
            rate: 0,
            parent: 0,
            revoked: false,
        });
        Some(id)
    }

    fn has_active_resource(&self, resource: Resource) -> bool {
        self.caps
            .iter()
            .flatten()
            .any(|c| c.resource == resource && !c.revoked)
    }

    /// Derive a sub-capability on the same resource with a subset of
    /// permissions, owned by `new_owner`. Authority cannot be escalated.
    pub fn delegate(&mut self, parent_id: u16, new_owner: u8, perms: u8) -> Option<u16> {
        let parent = self.find(parent_id)?;
        if parent.revoked || perms == 0 || (perms & !parent.perms) != 0 {
            return None;
        }
        let resource = parent.resource;
        let idx = self.caps.iter().position(|c| c.is_none())?;
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.caps[idx] = Some(Capability {
            id,
            resource,
            owner: new_owner,
            perms,
            rate: 0,
            parent: parent_id,
            revoked: false,
        });
        Some(id)
    }

    /// Root ancestor id of a capability lineage (for shared pin ownership).
    pub fn root_of(&self, id: u16) -> u16 {
        let mut cur = id;
        for _ in 0..MAX_CAPS {
            match self.find(cur) {
                Some(c) if c.parent != 0 => cur = c.parent,
                _ => return cur,
            }
        }
        cur
    }

    /// Per-tick rate limit accounting (indexed by capability slot, not raw id).
    pub fn charge_rate(&mut self, id: u16, max_rate: u8) -> bool {
        match self.find_mut(id) {
            Some(c) if !c.revoked => {
                if c.rate >= max_rate {
                    false
                } else {
                    c.rate += 1;
                    true
                }
            }
            _ => false,
        }
    }

    pub fn reset_rates(&mut self) {
        for slot in self.caps.iter_mut().flatten() {
            slot.rate = 0;
        }
    }

    pub fn check(&self, id: u16, caller: u8, need: Perm) -> bool {
        match self.find(id) {
            Some(c) => !c.revoked && c.owner == caller && (c.perms & (need as u8)) != 0,
            None => false,
        }
    }

    pub fn resource_of(&self, id: u16) -> Option<Resource> {
        self.find(id).map(|c| c.resource)
    }

    pub fn is_active(&self, id: u16) -> bool {
        self.find(id).map(|c| !c.revoked).unwrap_or(false)
    }

    /// Revoke a capability and cascade to all delegated descendants.
    pub fn revoke(&mut self, id: u16) -> bool {
        if self.find_mut(id).is_none() {
            return false;
        }
        if let Some(c) = self.find_mut(id) {
            c.revoked = true;
        }
        loop {
            let mut changed = false;
            let mut to_revoke = [0u16; MAX_CAPS];
            let mut n = 0usize;
            for slot in self.caps.iter().flatten() {
                if !slot.revoked
                    && self.find(slot.parent).map(|p| p.revoked).unwrap_or(false)
                {
                    to_revoke[n] = slot.id;
                    n += 1;
                }
            }
            for id in to_revoke.iter().take(n) {
                if let Some(c) = self.find_mut(*id) {
                    c.revoked = true;
                    changed = true;
                }
            }
            if !changed {
                return true;
            }
        }
    }

    pub fn transfer(&mut self, id: u16, from: u8, to: u8) -> bool {
        match self.find_mut(id) {
            Some(c) if !c.revoked && c.owner == from => {
                c.owner = to;
                true
            }
            _ => false,
        }
    }

    fn find(&self, id: u16) -> Option<&Capability> {
        self.caps.iter().flatten().find(|c| c.id == id)
    }

    fn find_mut(&mut self, id: u16) -> Option<&mut Capability> {
        self.caps.iter_mut().flatten().find(|c| c.id == id)
    }
}

impl Default for CapTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Runtime invariant check, runnable both on the host and on the target.
pub fn selftest() -> bool {
    let mut t = CapTable::new();
    let Some(id) = t.grant(Resource::Gpio(8), 0, Perm::Write as u8) else {
        return false;
    };
    if !t.check(id, 0, Perm::Write)
        || t.check(id, 0, Perm::Read)
        || t.check(id, 1, Perm::Write)
        || t.grant(Resource::Gpio(8), 1, Perm::Write as u8).is_some()
    {
        return false;
    }
    if !t.transfer(id, 0, 1) || t.check(id, 0, Perm::Write) || !t.check(id, 1, Perm::Write) {
        return false;
    }
    t.revoke(id) && !t.check(id, 1, Perm::Write)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_ownership_and_permissions() {
        assert!(selftest());
    }
}
