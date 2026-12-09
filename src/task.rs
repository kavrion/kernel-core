//! Task and scheduler vocabulary.
//!
//! Policy lives in `kernel`; this module defines the ABI between the core
//! and the scheduler.

use crate::mem::PhysRange;

/// Process identifier.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct TaskId(pub u64);

/// Thread identifier.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ThreadId(pub u64);

/// Thread state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskState {
    Runnable,
    Running,
    Blocked,
    Sleeping,
    /// Parked by a stop signal until `SIGCONT` (or `SIGKILL`).
    Stopped,
    Zombie,
    Dead,
}

/// Saved CPU context.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Context {
    pub sp: u64,
    pub pc: u64,
    pub rflags: u64,
    pub cr3: u64,
}

/// A schedulable entity.
#[derive(Clone, Copy, Debug)]
pub struct Task {
    pub id: ThreadId,
    pub state: TaskState,
    pub context: Context,
    pub priority: u8,
    pub kernel_stack: Option<PhysRange>,
}

impl Task {
    pub const fn new(id: ThreadId, context: Context) -> Self {
        Self {
            id,
            state: TaskState::Runnable,
            context,
            priority: 0,
            kernel_stack: None,
        }
    }

    pub fn set_state(&mut self, state: TaskState) {
        self.state = state;
    }

    pub fn is_runnable(&self) -> bool {
        matches!(self.state, TaskState::Runnable | TaskState::Running)
    }
}

/// Scheduler contract.
pub trait Scheduler {
    fn enqueue(&mut self, task: Task);
    fn pick_next(&mut self) -> Option<Task>;
    fn tick(&mut self);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_lifecycle() {
        let mut task = Task::new(ThreadId(1), Context::default());
        assert!(task.is_runnable());
        task.set_state(TaskState::Blocked);
        assert!(!task.is_runnable());
        task.set_state(TaskState::Dead);
        assert_eq!(task.state, TaskState::Dead);
    }
}
