/// Seal a byte before it leaves the vault.
pub fn seal(value: u8) -> u8 { value ^ 42 }
