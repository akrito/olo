//! An answer belongs to one question. A terminal can ask again as soon as
//! a window closes, even while an earlier sensor result is on its way.
use std::{any::Any, collections::HashMap};

use olo_kit::{Proxy, View, WindowHandle};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Question {
    generation: u64,
    number: u64,
}

#[derive(Default)]
pub struct Questions {
    generation: u64,
    next: u64,
    windows: HashMap<Question, Box<dyn FnOnce() + Send>>,
}

pub struct Deferred {
    generation: u64,
    message: Box<dyn Any + Send>,
}

impl Questions {
    pub fn begin(&mut self) -> Question {
        self.next += 1;
        Question { generation: self.generation, number: self.next }
    }

    pub fn watch<V: View>(&mut self, question: Question, window: WindowHandle<V>) {
        self.windows.insert(question, Box::new(move || window.close()));
    }

    pub fn finish(&mut self, question: Question) -> bool {
        self.windows.remove(&question).is_some()
    }

    /// File panels and background work can outlive the open store too.
    pub fn replies(&self, proxy: &Proxy) -> Proxy {
        let (proxy, generation) = (proxy.clone(), self.generation);
        Proxy::new(move |message| proxy.send(Deferred { generation, message }))
    }

    pub fn receive(&self, reply: Deferred) -> Option<Box<dyn Any + Send>> {
        (self.generation == reply.generation).then_some(reply.message)
    }

    pub fn retire(&mut self) {
        self.generation += 1;
        self.next = 0;
        for (_, close) in self.windows.drain() {
            close();
        }
    }
}
