use crate::cipher::seal;
pub fn dispatch(packet: u8) -> u8 { seal(packet) }
