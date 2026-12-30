//! Takes the advertisements out of what the controller sends. They go to
//! xng's own parser, which knows fragments and Bluetooth 5, and the host
//! library never sees them: it would panic on a malformed one.

use crate::Radio;
use core::convert::Infallible;
use core::marker::PhantomData;
use bt_hci_transport::{PacketKind, PacketToController, PacketToHost, ReadHciError, Transport};
use embedded_io::{ErrorType, Read, Write};
use embedded_io_async::{Read as AsyncRead, Write as AsyncWrite};

/// The longest packet with its type: what bt-hci has room for, too.
const LONGEST: usize = 259;

/// A packet as it came, from its type on.
struct Raw<'a>(&'a [u8]);

/// The length of a header, and that of what follows it.
fn header(kind: PacketKind) -> usize {
    if kind == PacketKind::Event { 2 } else { 4 }
}

fn rest(head: &[u8]) -> usize {
    match *head {
        [_, n] => n as usize,
        // The two highest bits are reserved, or flags for isochronous data.
        [_, _, lo, hi] => u16::from_le_bytes([lo, hi & 0x3F]) as usize,
        _ => 0,
    }
}

impl<'d> PacketToHost<'d> for Raw<'d> {
    fn read_hci<R: Read>(kind: PacketKind, data: &mut R, buf: &'d mut [u8]) -> Result<Self, ReadHciError<R::Error>> {
        let start = 1 + header(kind);
        buf[0] = kind as u8;
        data.read_exact(&mut buf[1..start])?;
        let end = start + rest(&buf[1..start]);
        data.read_exact(buf.get_mut(start..end).ok_or(ReadHciError::BufferTooSmall)?)?;
        Ok(Self(&buf[..end]))
    }

    async fn read_hci_async<R: AsyncRead>(kind: PacketKind, data: &mut R, buf: &'d mut [u8]) -> Result<Self, ReadHciError<R::Error>> {
        let start = 1 + header(kind);
        buf[0] = kind as u8;
        data.read_exact(&mut buf[1..start]).await?;
        let end = start + rest(&buf[1..start]);
        data.read_exact(buf.get_mut(start..end).ok_or(ReadHciError::BufferTooSmall)?).await?;
        Ok(Self(&buf[..end]))
    }
}

/// A packet to send, encoded. bt-hci 0.10.1 does it right only when not async:
/// its async way gives a list of bytes a length that is one too large, and the
/// controller refuses the advertisement's data (0x12).
struct Written<'a, P>(&'a [u8], PhantomData<P>);

impl<P: PacketToController> PacketToController for Written<'_, P> {
    const KIND: PacketKind = P::KIND;

    fn size(&self) -> usize {
        self.0.len()
    }

    fn write_hci<W: Write>(&self, mut writer: W) -> Result<(), W::Error> {
        writer.write_all(self.0)
    }

    async fn write_hci_async<W: AsyncWrite>(&self, mut writer: W) -> Result<(), W::Error> {
        writer.write_all(self.0).await
    }
}

pub struct Tap<'a, T> {
    transport: &'a T,
    radio: &'a Radio,
}

impl<'a, T> Tap<'a, T> {
    pub fn new(transport: &'a T, radio: &'a Radio) -> Self {
        Self { transport, radio }
    }
}

impl<T: Transport> ErrorType for Tap<'_, T> {
    type Error = T::Error;
}

impl<T: Transport<Error: From<ReadHciError<Infallible>>>> Transport for Tap<'_, T> {
    async fn read<'a, P: PacketToHost<'a>>(&self, rx: &'a mut [u8]) -> Result<P, Self::Error> {
        let mut buf = [0; LONGEST];
        loop {
            let Raw(packet) = self.transport.read(&mut buf).await?;
            // LE Meta: Advertising Report, Extended Advertising Report.
            if let [4, 0x3E, _, 0x02 | 0x0D, ..] = packet {
                self.radio.push(packet);
                continue;
            }
            // Command Complete, Command Status: the host names no command in its errors.
            if let [4, 0x0E, _, _, lo, hi, status, ..] | [4, 0x0F, _, status, _, lo, hi, ..] = *packet {
                if status != 0 {
                    self.radio.refused.set(Some((u16::from_le_bytes([lo, hi]), status)));
                }
            }
            let mut rest = packet;
            let kind = PacketKind::read(&mut rest)?;
            return Ok(P::read_hci(kind, &mut rest, rx)?);
        }
    }

    async fn write<P: PacketToController>(&self, tx: &P) -> Result<(), Self::Error> {
        let mut bytes = [0; LONGEST];
        let mut space = &mut bytes[..];
        tx.write_hci(&mut space).map_err(|_| ReadHciError::<Infallible>::BufferTooSmall)?;
        let n = LONGEST - space.len();
        self.transport.write(&Written::<P>(&bytes[..n], PhantomData)).await
    }
}
