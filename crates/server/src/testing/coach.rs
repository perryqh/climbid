//! A stand-in coach for tests: answers what it's told, without a network, and
//! notes every photo it was shown.

use crate::coach::{Advice, Advisor, Ask, Coach, DEFAULT_MODEL, Limits};
use anyhow::{Result, bail};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

/// Answers each ask with `advice` (or fails, when None), billed as 1,600
/// input and 150 output tokens.
pub struct Scripted {
    pub advice: Mutex<Option<String>>,
    /// Every ask, in order.
    pub asks: Mutex<Vec<Ask>>,
}

impl Scripted {
    pub fn new(advice: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            advice: Mutex::new(advice.map(str::to_string)),
            asks: Mutex::default(),
        })
    }

    pub fn asks(&self) -> Vec<Ask> {
        self.asks.lock().unwrap().clone()
    }
}

impl Advisor for Scripted {
    fn model(&self) -> &str {
        DEFAULT_MODEL
    }

    fn advise<'a>(
        &'a self,
        ask: &'a Ask,
    ) -> Pin<Box<dyn Future<Output = Result<Advice>> + Send + 'a>> {
        Box::pin(async move {
            self.asks.lock().unwrap().push(ask.clone());
            let Some(text) = self.advice.lock().unwrap().clone() else {
                bail!("the coach is down");
            };
            Ok(Advice {
                text,
                input_tokens: 1600,
                output_tokens: 150,
            })
        })
    }
}

/// A coach answering through `advisor`, with an in-memory ledger.
pub fn coach(advisor: Arc<Scripted>, limits: Limits) -> Coach {
    Coach::new(
        advisor,
        climbid_engine_store::coaching::Ledger::memory().unwrap(),
        limits,
    )
    .unwrap()
}
