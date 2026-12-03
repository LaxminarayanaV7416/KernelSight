// pub type ProcFSPID = u64;

pub enum PIDActions {
    Add(u64),
    Update(u64),
    Remove(u64),
}

pub enum CgroupActions {
    Add(String),
    Update(String),
    Remove(String),
}
