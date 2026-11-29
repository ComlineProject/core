//! A [`Spec`] from the fuzzer's bytes, of the same shapes as `gen` draws:
//! counts in the same ranges, every pick a number resolved later. An input
//! that runs out reads as zeros, which is the simplest graph.

use arbitrary::{Arbitrary, Result, Unstructured};

use crate::history::{Action, Edit, History, Level, Release};
use crate::model::Handshake;
use crate::spec::*;

fn below(u: &mut Unstructured, n: u8) -> Result<u8> {
    u.int_in_range(0..=n - 1)
}

fn count(u: &mut Unstructured, from: usize, to: usize) -> Result<usize> {
    u.int_in_range(from..=to)
}

fn handshake(u: &mut Unstructured) -> Result<Handshake> {
    Ok(match below(u, 11)? {
        0..=7 => Handshake::Default,
        8 | 9 => Handshake::None,
        _ => Handshake::Comline1,
    })
}

fn inner(u: &mut Unstructured) -> Result<InnerSpec> {
    Ok(match below(u, 8)? {
        0..=4 => InnerSpec::Nothing,
        5 => InnerSpec::Plain,
        _ => InnerSpec::Keyed,
    })
}

fn marker(u: &mut Unstructured) -> Result<AckSpec> {
    Ok(match below(u, 19)? {
        0..=2 => AckSpec::Nothing,
        3..=5 => AckSpec::Plain,
        6 | 7 => AckSpec::Needed,
        8..=17 => AckSpec::Auto,
        _ => AckSpec::Keys(below(u, 64)?),
    })
}

fn package_ack(u: &mut Unstructured) -> Result<AckSpec> {
    Ok(match below(u, 15)? {
        0..=7 => AckSpec::Nothing,
        8 => AckSpec::Plain,
        9 => AckSpec::Needed,
        10..=13 => AckSpec::Auto,
        _ => AckSpec::Keys(below(u, 64)?),
    })
}

fn ty(u: &mut Unstructured) -> Result<TySpec> {
    let kind = match below(u, 25)? {
        0..=3 => TyKind::Str { bounded: true },
        4..=6 => TyKind::Bytes { bounded: true },
        7..=16 => TyKind::Struct { array: false },
        17 | 18 => TyKind::Struct { array: true },
        19..=21 => TyKind::Str { bounded: false },
        _ => TyKind::Bytes { bounded: false },
    };
    Ok(TySpec { kind, pick: u.arbitrary()?, mark: inner(u)? })
}

fn tys(u: &mut Unstructured, from: usize, to: usize) -> Result<Vec<TySpec>> {
    (0..count(u, from, to)?).map(|_| ty(u)).collect()
}

fn change_ty(u: &mut Unstructured) -> Result<TySpec> {
    let kind = match below(u, 7)? {
        0 | 1 => TyKind::Str { bounded: false },
        2 | 3 => TyKind::Bytes { bounded: false },
        4 => TyKind::Str { bounded: true },
        _ => TyKind::Struct { array: u.arbitrary()? },
    };
    Ok(TySpec { kind, pick: u.arbitrary()?, mark: inner(u)? })
}

fn accept(u: &mut Unstructured) -> Result<AcceptSpec> {
    Ok(match below(u, 16)? {
        0..=5 => AcceptSpec::Exact,
        6..=10 => AcceptSpec::Pinned,
        11 => AcceptSpec::Omit,
        12 => AcceptSpec::Set(below(u, 32)?),
        13 => AcceptSpec::Plus(1 + below(u, 31)?),
        14 => AcceptSpec::PinnedWithout(u.arbitrary()?),
        _ => AcceptSpec::PinnedPlus,
    })
}

fn dep(u: &mut Unstructured) -> Result<DepSpec> {
    let accepts = (0..count(u, 0, 5)?).map(|_| accept(u)).collect::<Result<_>>()?;
    Ok(DepSpec { on: u.arbitrary()?, accepts, reversed: below(u, 6)? == 0 })
}

fn structure(u: &mut Unstructured) -> Result<StructSpec> {
    Ok(StructSpec { max_depth: below(u, 3)? != 0, fields: tys(u, 1, 3)?, mark: inner(u)? })
}

fn protocol(u: &mut Unstructured) -> Result<ProtocolSpec> {
    Ok(ProtocolSpec { handshake: handshake(u)?, marker: marker(u)?, args: tys(u, 1, 2)?, mark: inner(u)? })
}

fn schema(u: &mut Unstructured) -> Result<SchemaSpec> {
    let structs = (0..count(u, 1, 3)?).map(|_| structure(u)).collect::<Result<_>>()?;
    let protocols = (0..count(u, 1, 2)?).map(|_| protocol(u)).collect::<Result<_>>()?;
    Ok(SchemaSpec { structs, protocols })
}

fn package(u: &mut Unstructured) -> Result<PackageSpec> {
    Ok(PackageSpec {
        gate: below(u, 20)? != 0,
        handshake: handshake(u)?,
        unverified: package_ack(u)?,
        schemas: (0..count(u, 1, 2)?).map(|_| schema(u)).collect::<Result<_>>()?,
        deps: (0..count(u, 1, 2)?).map(|_| dep(u)).collect::<Result<_>>()?,
    })
}

fn change(u: &mut Unstructured) -> Result<Option<Change>> {
    let (pkg, schema, strukt) = (u.arbitrary()?, u.arbitrary()?, u.arbitrary()?);
    Ok(match below(u, 12)? {
        0 | 1 => None,
        2..=5 => Some(Change::AddField { pkg, schema, strukt, ty: change_ty(u)? }),
        6..=9 => Some(Change::SwapField { pkg, schema, strukt, field: u.arbitrary()?, ty: change_ty(u)? }),
        10 => Some(Change::SetHandshake { pkg, handshake: handshake(u)? }),
        _ => Some(Change::SetProtocolHandshake { pkg, schema, protocol: strukt, handshake: handshake(u)? }),
    })
}

impl<'a> Arbitrary<'a> for Spec {
    fn arbitrary(u: &mut Unstructured<'a>) -> Result<Self> {
        let packages = (0..count(u, 1, 3)?).map(|_| package(u)).collect::<Result<_>>()?;
        Ok(Spec { packages, change: change(u)? })
    }
}

fn edit_ty(u: &mut Unstructured) -> Result<TySpec> {
    // As often unbounded as `gen` draws it: one in 21.
    let kind = match below(u, 22)? {
        0..=5 => TyKind::Str { bounded: true },
        6..=10 => TyKind::Bytes { bounded: true },
        11..=18 => TyKind::Struct { array: false },
        19 | 20 => TyKind::Struct { array: true },
        _ => {
            if u.arbitrary()? {
                TyKind::Str { bounded: false }
            } else {
                TyKind::Bytes { bounded: false }
            }
        }
    };
    Ok(TySpec { kind, pick: u.arbitrary()?, mark: inner(u)? })
}

fn edit(u: &mut Unstructured) -> Result<Edit> {
    let (pkg, schema, strukt, field): (u8, u8, u8, u8) = (u.arbitrary()?, u.arbitrary()?, u.arbitrary()?, u.arbitrary()?);
    Ok(match below(u, 28)? {
        0..=3 => Edit::AddField { pkg, schema, strukt, ty: edit_ty(u)? },
        4..=7 => Edit::SwapField { pkg, schema, strukt, field, ty: edit_ty(u)? },
        8 | 9 => Edit::RemoveField { pkg, schema, strukt, field },
        10..=12 => Edit::SetBound { pkg, schema, strukt, field, bounded: below(u, 4)? != 0 },
        13 => Edit::SetMaxDepth { pkg, schema, strukt, on: u.arbitrary()? },
        14 => Edit::AddStruct { pkg, schema, fields: (0..count(u, 1, 2)?).map(|_| edit_ty(u)).collect::<Result<_>>()? },
        15 | 16 => Edit::AddProtocol { pkg, schema, protocol: protocol(u)? },
        17 => Edit::RemoveProtocol { pkg, schema, protocol: field },
        18 => Edit::AddSchema { pkg, schema: self::schema(u)? },
        19 | 20 => Edit::SetHandshake { pkg, handshake: handshake(u)? },
        21 | 22 => Edit::SetProtocolHandshake { pkg, schema, protocol: field, handshake: handshake(u)? },
        23 | 24 => Edit::AddDependency { pkg, dep: dep(u)? },
        _ => Edit::RemoveDependency { pkg, dep: field },
    })
}

fn release(u: &mut Unstructured) -> Result<Release> {
    Ok(match below(u, 11)? {
        0..=7 => Release::Plain,
        8 | 9 => Release::Raise(match below(u, 3)? {
            0 => Level::Patch,
            1 => Level::Minor,
            _ => Level::Major,
        }),
        _ => Release::Stable,
    })
}

fn action(u: &mut Unstructured) -> Result<Action> {
    Ok(match below(u, 17)? {
        0..=9 => Action::Edit(edit(u)?),
        10..=13 => Action::Build,
        _ => Action::Release(release(u)?),
    })
}

impl<'a> Arbitrary<'a> for History {
    fn arbitrary(u: &mut Unstructured<'a>) -> Result<Self> {
        let packages = (0..count(u, 1, 3)?).map(|_| package(u)).collect::<Result<_>>()?;
        let actions = (0..count(u, 0, 9)?).map(|_| action(u)).collect::<Result<_>>()?;
        Ok(History { spec: Spec { packages, change: None }.well_written().mostly_bounded(), actions })
    }
}
