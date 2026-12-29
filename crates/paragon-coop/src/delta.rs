//! Differences against the last frame *sent* on an ordered stream. Area and object identity
//! changes require a keyframe. Every numeric value is an absolute replacement, so floating
//! point error never accumulates across updates.
use crate::{Snapshot, Unit};
use serde::de::DeserializeOwned;
use std::io::{self, Read};

const LIMIT: usize = 64 * 1024;

// Big-endian sequence, clock, metadata mask, changed unit and prop counts, then those
// records in the order of the base frame. The locomotion mix only travels on change.
const HEADER: usize = 16;
const POSITION: u8 = 1;
const FACING: u8 = 2;
const VITALS: u8 = 4;
const STATUS: u8 = 8;
const TARGET: u8 = 16;
const ANIMATION: u8 = 32;
const SPEED: u8 = 64;
const MOTION_MIX: u8 = 128;

fn status(u: &Unit) -> u8 {
    u.dead as u8
        | (u.fighting as u8) << 1
        | (u.armed[0] as u8) << 2
        | (u.armed[1] as u8) << 3
        | (u.moving as u8) << 4
        | (u.transition as u8) << 5
}

fn unit(out: &mut Vec<u8>, old: &Unit, new: &Unit) -> Option<bool> {
    if old.id != new.id
        || old.tag != new.tag
        || old.template != new.template
        || old.party != new.party
        || old.hero != new.hero
    {
        return None;
    }
    let mut mask = 0;
    if old.position.map(f32::to_bits) != new.position.map(f32::to_bits) {
        mask |= POSITION;
    }
    if old.facing.to_bits() != new.facing.to_bits() {
        mask |= FACING;
    }
    if old.hp.to_bits() != new.hp.to_bits() || old.stamina.to_bits() != new.stamina.to_bits() {
        mask |= VITALS;
    }
    if status(old) != status(new) {
        mask |= STATUS;
    }
    if old.target != new.target {
        mask |= TARGET;
    }
    if old.action != new.action || old.plays != new.plays {
        mask |= ANIMATION;
    }
    if old.speed.to_bits() != new.speed.to_bits() {
        mask |= SPEED;
    }
    if old.motion_mix != new.motion_mix {
        mask |= MOTION_MIX;
    }
    if mask == 0 {
        return Some(false);
    }
    out.extend(new.id.to_be_bytes());
    out.push(mask);
    if mask & POSITION != 0 {
        for v in new.position {
            out.extend(v.to_be_bytes());
        }
    }
    if mask & FACING != 0 {
        out.extend(new.facing.to_be_bytes());
    }
    if mask & VITALS != 0 {
        out.extend(new.hp.to_be_bytes());
        out.extend(new.stamina.to_be_bytes());
    }
    if mask & STATUS != 0 {
        out.push(status(new));
    }
    if mask & TARGET != 0 {
        out.push(new.target.is_some() as u8);
        if let Some(id) = new.target {
            out.extend(id.to_be_bytes());
        }
    }
    if mask & ANIMATION != 0 {
        out.extend((new.action as u16).to_be_bytes());
        out.extend(new.plays.to_be_bytes());
    }
    if mask & SPEED != 0 {
        out.extend(new.speed.to_be_bytes());
    }
    if mask & MOTION_MIX != 0 {
        out.push(new.motion_mix.is_some() as u8);
        if let Some(mix) = new.motion_mix {
            out.extend(mix);
        }
    }
    Some(true)
}

// Only infrequent, variable-length fields use length-prefixed JSON. The bit distinguishes
// "clear this optional value" from "inherit it". Active timers normally send only f32s.
const ACTOR: u16 = 1;
const SELECTION: u16 = 2;
const DESTINATIONS: u16 = 4;
const EQUIPMENT: u16 = 8;
const AIM: u16 = 16;
const MODES: u16 = 32;
const MESSAGE: u16 = 64;
const COOLDOWNS: u16 = 128;
const TIMERS: u16 = 256;
const PAUSED: u16 = 512;
const TACTICAL: u16 = 1024;

pub(crate) fn encode(previous: &Snapshot, next: &Snapshot, base: u32) -> Option<Vec<u8>> {
    if previous.units.len() != next.units.len()
        || previous.props.len() != next.props.len()
        || previous.area != next.area
        || previous.area_tag != next.area_tag
        || previous.dialogue != next.dialogue
        || previous.scene != next.scene
        || !previous.valid()
        || !next.valid()
    {
        return None;
    }
    let mut out = Vec::with_capacity(96);
    out.extend(base.to_be_bytes());
    out.extend(next.world_ms.to_be_bytes());
    out.resize(HEADER, 0);
    for (old, new) in previous.units.iter().zip(&next.units) {
        if unit(&mut out, old, new)? {
            out[14] += 1;
        }
    }
    for (old, new) in previous.props.iter().zip(&next.props) {
        if old.id != new.id
            || old.tag != new.tag
            || old.template != new.template
            || old.door != new.door
            || old.position.map(f32::to_bits) != new.position.map(f32::to_bits)
        {
            return None;
        }
        if old.state != new.state {
            out[15] += 1;
            out.extend(new.id.to_be_bytes());
            out.extend((new.state as u16).to_be_bytes());
        }
    }
    let mut flags = if next.paused { PAUSED } else { 0 };
    if next.tactical_pause {
        flags |= TACTICAL;
    }
    macro_rules! field {
        ($bit:ident, $name:ident) => {
            if previous.$name != next.$name {
                flags |= $bit;
                let data = serde_json::to_vec(&next.$name).ok()?;
                out.extend(u16::try_from(data.len()).ok()?.to_be_bytes());
                out.extend(data);
            }
        };
    }
    field!(ACTOR, actor);
    field!(SELECTION, selection);
    field!(DESTINATIONS, destinations);
    field!(EQUIPMENT, equipment);
    field!(AIM, aim);
    field!(MODES, modes);
    field!(MESSAGE, message);
    if previous.cooldowns != next.cooldowns {
        if previous.cooldowns.len() == next.cooldowns.len()
            && previous
                .cooldowns
                .iter()
                .zip(&next.cooldowns)
                .all(|(a, b)| a.0 == b.0 && a.1 == b.1 && a.3 == b.3)
        {
            flags |= TIMERS;
            for (_, _, left, _) in &next.cooldowns {
                out.extend(left.to_be_bytes());
            }
        } else {
            field!(COOLDOWNS, cooldowns);
        }
    }
    out[12..14].copy_from_slice(&flags.to_be_bytes());
    (out.len() <= LIMIT).then_some(out)
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid or stale co-op delta")
}

struct Reader<'a>(&'a [u8]);
impl Reader<'_> {
    fn bytes<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut bytes = [0; N];
        self.0.read_exact(&mut bytes).map_err(|_| invalid())?;
        Ok(bytes)
    }
    fn byte(&mut self) -> io::Result<u8> {
        Ok(self.bytes::<1>()?[0])
    }
    fn id(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.bytes()?))
    }
    fn float(&mut self) -> io::Result<f32> {
        Ok(f32::from_be_bytes(self.bytes()?))
    }
    fn json<T: DeserializeOwned>(&mut self) -> io::Result<T> {
        let len = usize::from(u16::from_be_bytes(self.bytes()?));
        let (data, rest) = self.0.split_at_checked(len).ok_or_else(invalid)?;
        self.0 = rest;
        serde_json::from_slice(data).map_err(|_| invalid())
    }

    fn unit(&mut self, u: &mut Unit) -> io::Result<()> {
        let mask = self.byte()?;
        if mask == 0 {
            return Err(invalid());
        }
        if mask & POSITION != 0 {
            u.position = [self.float()?, self.float()?, self.float()?];
        }
        if mask & FACING != 0 {
            u.facing = self.float()?;
        }
        if mask & VITALS != 0 {
            u.hp = self.float()?;
            u.stamina = self.float()?;
        }
        if mask & STATUS != 0 {
            let bits = self.byte()?;
            if bits > 63 {
                return Err(invalid());
            }
            u.dead = bits & 1 != 0;
            u.fighting = bits & 2 != 0;
            u.armed = [bits & 4 != 0, bits & 8 != 0];
            u.moving = bits & 16 != 0;
            u.transition = bits & 32 != 0;
        }
        if mask & TARGET != 0 {
            u.target = match self.byte()? {
                0 => None,
                1 => Some(self.id()?),
                _ => return Err(invalid()),
            };
        }
        if mask & ANIMATION != 0 {
            u.action = i32::from(u16::from_be_bytes(self.bytes()?));
            u.plays = self.id()?;
        }
        if mask & SPEED != 0 {
            u.speed = self.float()?;
        }
        if mask & MOTION_MIX != 0 {
            u.motion_mix = match self.byte()? {
                0 => None,
                1 => Some(self.bytes()?),
                _ => return Err(invalid()),
            };
        }
        Ok(())
    }
}

pub(crate) fn decode(previous: &Snapshot, bytes: &[u8], base: u32) -> io::Result<Snapshot> {
    let mut data = Reader(bytes);
    if bytes.len() > LIMIT || data.id()? != base {
        return Err(invalid());
    }
    let clock = i64::from_be_bytes(data.bytes()?);
    let flags = u16::from_be_bytes(data.bytes()?);
    let units = usize::from(data.byte()?);
    let props = usize::from(data.byte()?);
    if flags >= TACTICAL << 1
        || flags & (TIMERS | COOLDOWNS) == TIMERS | COOLDOWNS
        || (flags & TIMERS != 0 && previous.cooldowns.is_empty())
        || units > previous.units.len()
        || props > previous.props.len()
        || !previous.valid()
    {
        return Err(invalid());
    }
    let mut frame = previous.clone();
    frame.world_ms = clock;
    frame.paused = flags & PAUSED != 0;
    frame.tactical_pause = flags & TACTICAL != 0;
    // Forward-only scans reject repeated, unknown or out-of-order IDs in linear time.
    let mut actors = frame.units.iter_mut();
    for _ in 0..units {
        let id = data.id()?;
        data.unit(actors.find(|u| u.id == id).ok_or_else(invalid)?)?;
    }
    let mut scenery = frame.props.iter_mut();
    for _ in 0..props {
        let id = data.id()?;
        let prop = scenery.find(|p| p.id == id).ok_or_else(invalid)?;
        prop.state = i32::from(u16::from_be_bytes(data.bytes()?));
    }
    macro_rules! field {
        ($bit:ident, $name:ident) => {
            if flags & $bit != 0 {
                frame.$name = data.json()?;
            }
        };
    }
    field!(ACTOR, actor);
    field!(SELECTION, selection);
    field!(DESTINATIONS, destinations);
    field!(EQUIPMENT, equipment);
    field!(AIM, aim);
    field!(MODES, modes);
    field!(MESSAGE, message);
    field!(COOLDOWNS, cooldowns);
    if flags & TIMERS != 0 {
        for (_, _, left, _) in &mut frame.cooldowns {
            *left = data.float()?;
        }
    }
    if !data.0.is_empty() || !frame.valid() {
        return Err(invalid());
    }
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EquipmentResult, Prop};

    fn frame() -> Snapshot {
        let unit = |id| Unit {
            id,
            tag: format!("companion-{id}"),
            party: true,
            hp: 8.,
            ..Unit::default()
        };
        Snapshot {
            actor: Some(1),
            units: vec![unit(1), unit(2)],
            props: vec![Prop {
                id: 8,
                door: true,
                ..Prop::default()
            }],
            ..Snapshot::default()
        }
    }

    fn round_trip(from: &Snapshot, to: &Snapshot) -> Vec<u8> {
        let bytes = encode(from, to, 19).unwrap();
        assert_eq!(decode(from, &bytes, 19).unwrap(), *to);
        bytes
    }

    #[test]
    fn one_mover_never_resends_a_crowded_area() {
        let mut a = frame();
        a.units = (1..=Snapshot::MAX_UNITS as u32)
            .map(|id| Unit {
                id,
                ..a.units[0].clone()
            })
            .collect();
        a.props = (1..=Snapshot::MAX_PROPS as u32)
            .map(|i| Prop {
                id: 1000 + i,
                ..a.props[0].clone()
            })
            .collect();
        a.cooldowns = vec![(3, "ice".into(), 5., 8.)];
        assert_eq!(round_trip(&a, &a).len(), HEADER);
        let mut b = a.clone();
        b.world_ms = 33;
        b.units[127].position = [1., -2., 1.234567];
        assert_eq!(round_trip(&a, &b).len(), HEADER + 17);
        b.units[127].facing = 90.;
        b.cooldowns[0].2 = 4.967;
        assert_eq!(round_trip(&a, &b).len(), HEADER + 21 + 4);
        for u in &mut b.units {
            u.facing = 89.;
        }
        for p in &mut b.props {
            p.state = 65535;
        }
        round_trip(&a, &b);
    }

    #[test]
    fn mutable_state_round_trips_including_cleared_values() {
        let a = frame();
        let mut b = frame();
        b.actor = Some(2);
        b.selection = vec![2];
        b.destinations = vec![(2, [1.01, 2.2, 3.34])];
        b.equipment = Some((
            19,
            EquipmentResult {
                done: true,
                ..Default::default()
            },
        ));
        b.aim = Some((8, 109));
        b.cooldowns = vec![(111, "item".into(), 1.5, 2.)];
        b.modes = vec![208];
        b.paused = true;
        b.tactical_pause = true;
        b.message = "Compañero".into();
        b.world_ms = i64::MAX;
        b.props[0].state = 4;
        b.units[0].dead = true;
        let u = &mut b.units[1];
        u.fighting = true;
        u.armed = [true, true];
        u.moving = true;
        u.hp = 5.25;
        u.stamina = 120.5;
        u.position = [-0.0, 0.00001, 123.];
        u.facing = -69.;
        u.action = 65535;
        u.plays = u32::MAX;
        u.speed = 1.125;
        u.target = Some(1);
        let bytes = round_trip(&a, &b);
        round_trip(&b, &a);
        for end in 0..bytes.len() {
            assert!(decode(&a, &bytes[..end], 19).is_err());
        }
    }

    #[test]
    fn movement_transitions_are_distinct_from_actions_and_cannot_replace_idle_or_death() {
        let mut a = frame();
        a.units[0].action = 74;
        let mut b = a.clone();
        b.units[0].transition = true;
        let mut bytes = round_trip(&a, &b);
        round_trip(&b, &a);
        assert_eq!(bytes.len(), HEADER + 6);
        bytes[HEADER + 5] |= 64;
        assert!(decode(&a, &bytes, 19).is_err());
        b.units[0].dead = true;
        assert!(!b.valid());
        b.units[0].dead = false;
        for action in [0, 1] {
            b.units[0].action = action;
            assert!(!b.valid());
        }
    }

    #[test]
    fn membership_changes_and_invalid_frames_cannot_be_patched() {
        let a = frame();
        let mut b = a.clone();
        b.units.swap(0, 1);
        assert!(encode(&a, &b, 0).is_none());
        b = a.clone();
        b.props[0].id = 4;
        assert!(encode(&a, &b, 0).is_none());
        b = a.clone();
        b.units[0].tag = "other".into();
        assert!(encode(&a, &b, 0).is_none());
        b = a.clone();
        b.units[0].hp = f32::NAN;
        assert!(encode(&a, &b, 0).is_none());
    }

    #[test]
    fn locomotion_mix_reconciles_then_clears_and_rejects_bad_anchors() {
        let a = frame();
        let mut b = a.clone();
        let mut mix = [0; 16];
        mix[0] = 21;
        mix[15] = 200;
        b.units[0].moving = true;
        b.units[0].action = 70;
        b.units[0].motion_mix = Some(mix);
        let bytes = round_trip(&a, &b);
        round_trip(&b, &a);
        let mut c = b.clone();
        c.units[0].motion_mix.as_mut().unwrap()[15] = 127;
        assert_eq!(round_trip(&b, &c).len(), HEADER + 5 + 17);
        for (i, v) in [(17, 2), (16, 22), (1, 255)] {
            let mut bad = bytes.clone();
            bad[bytes.len() - i] = v;
            assert!(decode(&a, &bad, 19).is_err());
        }
        b.units[0].moving = false;
        assert!(!b.valid());
    }

    #[test]
    fn rejects_stale_oversized_ambiguous_and_non_finite_patches() {
        let a = frame();
        let mut b = frame();
        b.units[0].facing = 2.;
        b.units[1].facing = 10.;
        let bytes = round_trip(&a, &b);
        assert!(decode(&a, &bytes, 20).is_err());
        assert!(decode(&a, &[0; LIMIT + 1], 0).is_err());
        let mut extra = bytes.clone();
        extra.push(0);
        assert!(decode(&a, &extra, 19).is_err());
        for (index, replacement) in [
            (12, 0x80),       // unknown metadata
            (14, 3),          // too many changed actors
            (15, 2),          // too many changed props
            (HEADER + 3, 42), // unknown object
            (HEADER + 4, 0),
            (HEADER + 4, 0x80),  // invalid optional mix tag
            (HEADER + 9 + 3, 1), // duplicate object
        ] {
            let mut bad = bytes.clone();
            bad[index] = replacement;
            assert!(decode(&a, &bad, 19).is_err(), "byte {index}");
        }
        let mut bad = bytes;
        bad[HEADER + 5..HEADER + 9].copy_from_slice(&f32::NAN.to_be_bytes());
        assert!(decode(&a, &bad, 19).is_err());
    }
}
