//! h3-quinn hides the send handle after accepting a request. Keep control
//! streams on that backend, but expose Quinn's stopped future for requests.
use bytes::{Buf, Bytes};
use futures::{StreamExt, stream::BoxStream};
use h3::quic::{
    self, ConnectionErrorIncoming as ConnectionError, StreamErrorIncoming as Error, StreamId,
    WriteBuf,
};
use std::{
    pin::Pin,
    task::{Context, Poll, ready},
};

pub(super) struct Transport {
    conn: quinn::Connection,
    control: h3_quinn::Connection,
    incoming: BoxStream<'static, Result<Bidi, ConnectionError>>,
}

impl Transport {
    pub fn new(conn: quinn::Connection) -> Self {
        let incoming = futures::stream::unfold(conn.clone(), |conn| async move {
            let next = conn
                .accept_bi()
                .await
                .map(|(send, recv)| Bidi(Output(send, None), Input(recv)))
                .map_err(|e| match e {
                    quinn::ConnectionError::ApplicationClosed(c) => {
                        ConnectionError::ApplicationClose {
                            error_code: c.error_code.into(),
                        }
                    }
                    quinn::ConnectionError::ConnectionClosed(c) => {
                        ConnectionError::ConnectionClosed {
                            error_code: c.error_code.into(),
                        }
                    }
                    quinn::ConnectionError::TimedOut => ConnectionError::Timeout,
                    other => ConnectionError::Undefined(std::sync::Arc::new(other)),
                });
            Some((next, conn))
        })
        .boxed();
        Self {
            control: h3_quinn::Connection::new(conn.clone()),
            conn,
            incoming,
        }
    }
}

impl quic::OpenStreams<Bytes> for Transport {
    type SendStream = h3_quinn::SendStream<Bytes>;
    type BidiStream = Bidi;
    fn poll_open_bidi(&mut self, _: &mut Context<'_>) -> Poll<Result<Bidi, Error>> {
        Poll::Ready(Err(Error::Unknown(
            "HTTP/3 servers cannot initiate bidirectional streams".into(),
        )))
    }
    fn poll_open_send(&mut self, cx: &mut Context<'_>) -> Poll<Result<Self::SendStream, Error>> {
        self.control.poll_open_send(cx)
    }
    fn close(&mut self, code: h3::error::Code, reason: &[u8]) {
        quic::OpenStreams::<Bytes>::close(&mut self.control, code, reason);
    }
}

impl quic::Connection<Bytes> for Transport {
    type RecvStream = h3_quinn::RecvStream;
    type OpenStreams = Self;
    fn poll_accept_recv(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Self::RecvStream, ConnectionError>> {
        quic::Connection::<Bytes>::poll_accept_recv(&mut self.control, cx)
    }
    fn poll_accept_bidi(&mut self, cx: &mut Context<'_>) -> Poll<Result<Bidi, ConnectionError>> {
        Poll::Ready(
            ready!(self.incoming.poll_next_unpin(cx)).expect("unfold always yields a result"),
        )
    }
    fn opener(&self) -> Self {
        Self::new(self.conn.clone())
    }
}

pub(super) struct Bidi(Output, Input);
pub(super) struct Output(quinn::SendStream, Option<WriteBuf<Bytes>>);
pub(super) struct Input(quinn::RecvStream);

impl Bidi {
    pub fn stopped(&self) -> impl Future<Output = ()> + Send + 'static + use<> {
        let stopped = self.0.0.stopped();
        async move {
            let _ = stopped.await;
        }
    }
}
impl quic::BidiStream<Bytes> for Bidi {
    type SendStream = Output;
    type RecvStream = Input;
    fn split(self) -> (Output, Input) {
        (self.0, self.1)
    }
}
impl quic::Is0rtt for Bidi {
    fn is_0rtt(&self) -> bool {
        self.1.0.is_0rtt()
    }
}
impl quic::RecvStream for Bidi {
    type Buf = Bytes;
    fn poll_data(&mut self, cx: &mut Context<'_>) -> Poll<Result<Option<Bytes>, Error>> {
        self.1.poll_data(cx)
    }
    fn stop_sending(&mut self, code: u64) {
        self.1.stop_sending(code)
    }
    fn recv_id(&self) -> StreamId {
        self.1.recv_id()
    }
}
impl quic::SendStream<Bytes> for Bidi {
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        self.0.poll_ready(cx)
    }
    fn poll_finish(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        self.0.poll_finish(cx)
    }
    fn reset(&mut self, code: u64) {
        self.0.reset(code)
    }
    fn send_id(&self) -> StreamId {
        self.0.send_id()
    }
    fn send_data<T: Into<WriteBuf<Bytes>>>(&mut self, data: T) -> Result<(), Error> {
        self.0.send_data(data)
    }
}

impl quic::RecvStream for Input {
    type Buf = Bytes;
    fn poll_data(&mut self, cx: &mut Context<'_>) -> Poll<Result<Option<Bytes>, Error>> {
        let mut data = [0; 16384];
        match ready!(self.0.poll_read(cx, &mut data)) {
            Ok(0) => Poll::Ready(Ok(None)),
            Ok(n) => Poll::Ready(Ok(Some(Bytes::copy_from_slice(&data[..n])))),
            Err(quinn::ReadError::Reset(code)) => Poll::Ready(Err(Error::StreamTerminated {
                error_code: code.into(),
            })),
            Err(e) => Poll::Ready(Err(Error::Unknown(Box::new(e)))),
        }
    }
    fn stop_sending(&mut self, code: u64) {
        let _ = self
            .0
            .stop(quinn::VarInt::from_u64(code).unwrap_or(quinn::VarInt::MAX));
    }
    fn recv_id(&self) -> StreamId {
        u64::from(self.0.id()).try_into().expect("QUIC stream id")
    }
}

impl quic::SendStream<Bytes> for Output {
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        if let Some(frame) = self.1.as_mut() {
            while frame.has_remaining() {
                let written = ready!(Pin::new(&mut self.0).poll_write(cx, frame.chunk())).map_err(
                    |e| match e {
                        quinn::WriteError::Stopped(code) => Error::StreamTerminated {
                            error_code: code.into(),
                        },
                        other => Error::Unknown(Box::new(other)),
                    },
                )?;
                frame.advance(written);
            }
            self.1 = None;
        }
        Poll::Ready(Ok(()))
    }
    fn poll_finish(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        ready!(self.poll_ready(cx))?;
        Poll::Ready(self.0.finish().map_err(|e| Error::Unknown(Box::new(e))))
    }
    fn reset(&mut self, code: u64) {
        let _ = self
            .0
            .reset(quinn::VarInt::from_u64(code).unwrap_or(quinn::VarInt::MAX));
    }
    fn send_id(&self) -> StreamId {
        u64::from(self.0.id()).try_into().expect("QUIC stream id")
    }
    fn send_data<T: Into<WriteBuf<Bytes>>>(&mut self, data: T) -> Result<(), Error> {
        if self.1.is_some() {
            return Err(Error::Unknown("HTTP/3 write already pending".into()));
        }
        self.1 = Some(data.into());
        Ok(())
    }
}
