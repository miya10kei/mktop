use crate::{
    docker::{ContainerKey, ContainerStats, ContainerSummary, LogLine},
    system::SystemSnapshot,
};

#[derive(Debug)]
pub enum Event {
    System(Box<SystemSnapshot>),
    Containers {
        host: usize,
        containers: Vec<ContainerSummary>,
    },
    HostDown {
        host: usize,
        error: String,
    },
    Stats {
        key: ContainerKey,
        stats: ContainerStats,
    },
    Top {
        key: ContainerKey,
        result: Result<TopTable, String>,
    },
    Logs {
        session: u64,
        lines: Vec<LogLine>,
    },
    LogsEnded {
        session: u64,
        reason: String,
    },
    Notice {
        text: String,
        is_error: bool,
    },
}

#[derive(Clone, Debug, Default)]
pub struct TopTable {
    pub titles: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl Event {
    pub fn info(text: String) -> Self {
        Self::Notice {
            text,
            is_error: false,
        }
    }

    pub fn error(text: String) -> Self {
        Self::Notice {
            text,
            is_error: true,
        }
    }
}
