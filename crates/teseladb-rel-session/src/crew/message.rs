//! What goes to the boxes of another node, as bytes.

use teseladb_rel_core::Oid;
use teseladb_types::{Decoder, Encoder};

use super::{Address, Errand, News, Terms};
use crate::guc::Lent;
use crate::node::message::{Decoded, bad, get_all};

fn put_address(e: &mut Encoder, at: Address) {
    e.u64(at.node).u64(at.number);
}

fn get_address(d: &mut Decoder<'_>) -> Decoded<Address> {
    Ok(Address { node: d.u64()?, number: d.u64()? })
}

fn get_place(d: &mut Decoder<'_>) -> Decoded<usize> {
    usize::try_from(d.var()?).or_else(|_| bad(d))
}

impl Terms {
    pub(crate) fn put(&self, e: &mut Encoder) {
        put_address(e, self.leader);
        e.u32(self.backend.cast_unsigned()).u32(self.database.0).u32(self.user.0);
        e.var(self.most as u64);
    }

    pub(crate) fn get(d: &mut Decoder<'_>) -> Decoded<Terms> {
        Ok(Terms {
            leader: get_address(d)?,
            backend: d.u32()?.cast_signed(),
            database: Oid(d.u32()?),
            user: Oid(d.u32()?),
            most: get_place(d)?,
        })
    }
}

impl Errand {
    fn put(&self, e: &mut Encoder) {
        e.var(self.number as u64).var(self.team.len() as u64);
        self.team.iter().for_each(|at| put_address(e, *at));
        e.bytes(&self.work).str(&self.text).i64(self.statement).i64(self.transaction);
        e.str(self.identity.as_deref().unwrap_or_default());
        e.var(self.settings.len() as u64);
        self.settings.iter().for_each(|lent| lent.put(e));
    }

    fn get(d: &mut Decoder<'_>) -> Decoded<Errand> {
        Ok(Errand {
            number: get_place(d)?,
            team: get_all(d, 16, get_address)?,
            work: d.bytes()?.to_vec(),
            text: d.str()?.to_owned(),
            statement: d.i64()?,
            transaction: d.i64()?,
            identity: Some(d.str()?.to_owned()).filter(|who| !who.is_empty()),
            settings: get_all(d, Lent::LEAST, Lent::get)?,
        })
    }
}

impl News {
    pub(super) fn put(&self, e: &mut Encoder) {
        match self {
            News::Work(errand) => errand.put(e.u8(1)),
            News::Frame(from, frame) => {
                e.u8(2).var(*from as u64).bytes(frame);
            }
            News::Read(bytes) => {
                e.u8(3).var(*bytes);
            }
            News::Granted(from, bytes) => {
                e.u8(4).var(*from as u64).var(*bytes);
            }
            News::Stop => {
                e.u8(5);
            }
            News::Cancel => {
                e.u8(6);
            }
            News::Gone(from) => {
                e.u8(7).var(*from as u64);
            }
            News::Ping => {
                e.u8(8);
            }
        }
    }

    pub(super) fn get(d: &mut Decoder<'_>) -> Decoded<News> {
        Ok(match d.u8()? {
            1 => News::Work(Box::new(Errand::get(d)?)),
            2 => News::Frame(get_place(d)?, d.bytes()?.to_vec()),
            3 => News::Read(d.var()?),
            4 => News::Granted(get_place(d)?, d.var()?),
            5 => News::Stop,
            6 => News::Cancel,
            7 => News::Gone(get_place(d)?),
            8 => News::Ping,
            _ => return bad(d),
        })
    }
}
