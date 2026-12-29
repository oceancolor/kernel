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
        for slot in self.caps.iter() {
            if let Some(c) = slot {
                if c.resource == resource && !c.revoked {
                    return None; // already owned
                }
            }
        }
        let idx = self.caps.iter().position(|c| c.is_none())?;
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.caps[idx] = Some(Capability {
            id,
            resource,
            owner,
            perms,
            revoked: false,
        });
        Some(id)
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

    pub fn revoke(&mut self, id: u16) -> bool {
        match self.find_mut(id) {
            Some(c) => {
                c.revoked = true;
                true
            }
            None => false,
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
