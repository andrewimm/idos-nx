
pub enum ChainElement {
    Read { paddr: u32, len: u32 },
    Write { paddr: u32, len: u32 },
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub struct ChainToken(pub u32);

impl ChainToken {}

pub struct VirtqResult {
    pub token: ChainToken,
    pub written_len: u32,
}
