use super::desc::DescIndex;

pub enum ChainElement {
    Read { paddr: u32, len: u32 },
    Write { paddr: u32, len: u32 },
}

pub struct ChainToken {
    pub id: u32,
    pub head_desc: DescIndex,
}

impl ChainToken {}

pub struct Completion {
    pub token: ChainToken,
    pub written_len: u32,
}
