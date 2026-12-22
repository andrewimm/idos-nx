use alloc::boxed::Box;
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

use idos_api::io::error::{IoError, IoResult};
use idos_api::io::sync::write_sync;
use idos_api::io::{Handle, Message};

use super::buf::IoBufMut;
use super::io::{read, Op};

/// A read that is submitted again after each completion. The op stays in
/// flight between calls to `poll_next`, so a caller that stops waiting (the
/// losing side of a `select`, say) does not lose the event.
struct Repeating<B: IoBufMut> {
    handle: Handle,
    state: State<B>,
}

enum State<B: IoBufMut> {
    Idle(B),
    Pending(Op<B>),
    Empty,
}

impl<B: IoBufMut> Repeating<B> {
    fn new(handle: Handle, buffer: B) -> Self {
        Self {
            handle,
            state: State::Pending(read(handle, buffer, 0)),
        }
    }

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<(IoResult, &B)> {
        if let State::Idle(_) = self.state {
            let State::Idle(buffer) = core::mem::replace(&mut self.state, State::Empty) else {
                unreachable!()
            };
            self.state = State::Pending(read(self.handle, buffer, 0));
        }
        let State::Pending(op) = &mut self.state else {
            unreachable!()
        };
        let Poll::Ready((result, buffer)) = Pin::new(op).poll(cx) else {
            return Poll::Pending;
        };
        self.state = State::Idle(buffer);
        let State::Idle(buffer) = &self.state else {
            unreachable!()
        };
        Poll::Ready((result, buffer))
    }
}

/// The interrupts arriving on an IRQ handle. Listening starts as soon as
/// this is created.
pub fn irqs(handle: Handle) -> Irqs {
    Irqs {
        source: Repeating::new(handle, Box::new([0u8; 1])),
    }
}

pub struct Irqs {
    source: Repeating<Box<[u8; 1]>>,
}

impl Irqs {
    /// Wait for the next interrupt. Call [`Irqs::ack`] once it is handled.
    pub fn next(&mut self) -> NextIrq<'_> {
        NextIrq { irqs: self }
    }

    /// Acknowledge the last interrupt so that the line can fire again.
    pub fn ack(&self) {
        let _ = write_sync(self.source.handle, &[], 0);
    }
}

pub struct NextIrq<'a> {
    irqs: &'a mut Irqs,
}

impl Future for NextIrq<'_> {
    type Output = IoResult;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<IoResult> {
        self.irqs.source.poll_next(cx).map(|(result, _)| result)
    }
}

/// The messages arriving on a message queue handle. Listening starts as soon
/// as this is created.
pub fn messages(handle: Handle) -> Messages {
    Messages {
        source: Repeating::new(handle, Box::new(Message::empty())),
    }
}

pub struct Messages {
    source: Repeating<Box<Message>>,
}

impl Messages {
    /// Wait for the next message. Resolves to the sender's task id and the
    /// message.
    pub fn next(&mut self) -> NextMessage<'_> {
        NextMessage { messages: self }
    }
}

pub struct NextMessage<'a> {
    messages: &'a mut Messages,
}

impl Future for NextMessage<'_> {
    type Output = Result<(u32, Message), IoError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.messages
            .source
            .poll_next(cx)
            .map(|(result, message)| result.map(|sender| (sender, **message)))
    }
}
