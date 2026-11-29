//! Lector/escritor NBT completo (port de parseNbt/writeNbt de src/core/nbtWriter.js).
//! Los compuestos conservan el orden de sus tags, así un level.dat reescrito
//! queda igual salvo lo que se cambió.

#[derive(Debug, Clone, PartialEq)]
pub enum Tag {
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    ByteArray(Vec<u8>),
    String(String),
    List(u8, Vec<Tag>),
    Compound(Vec<(String, Tag)>),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
}

impl Tag {
    fn id(&self) -> u8 {
        match self {
            Tag::Byte(_) => 1,
            Tag::Short(_) => 2,
            Tag::Int(_) => 3,
            Tag::Long(_) => 4,
            Tag::Float(_) => 5,
            Tag::Double(_) => 6,
            Tag::ByteArray(_) => 7,
            Tag::String(_) => 8,
            Tag::List(..) => 9,
            Tag::Compound(_) => 10,
            Tag::IntArray(_) => 11,
            Tag::LongArray(_) => 12,
        }
    }

    pub fn get(&self, name: &str) -> Option<&Tag> {
        match self {
            Tag::Compound(tags) => tags.iter().find(|(n, _)| n == name).map(|(_, t)| t),
            _ => None,
        }
    }

    /// Reemplaza (o agrega) `name`, cambiando también el tipo.
    pub fn set(&mut self, name: &str, value: Tag) {
        if let Tag::Compound(tags) = self {
            match tags.iter_mut().find(|(n, _)| n == name) {
                Some((_, t)) => *t = value,
                None => tags.push((name.to_string(), value)),
            }
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        Some(match self {
            Tag::Byte(v) => *v as f64,
            Tag::Short(v) => *v as f64,
            Tag::Int(v) => *v as f64,
            Tag::Long(v) => *v as f64,
            Tag::Float(v) => *v as f64,
            Tag::Double(v) => *v,
            _ => return None,
        })
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let end = self.pos.checked_add(n).filter(|e| *e <= self.buf.len()).ok_or("NBT truncado.")?;
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], String> {
        Ok(self.take(N)?.try_into().expect("longitud fija"))
    }

    fn len(&mut self) -> Result<usize, String> {
        let n = i32::from_be_bytes(self.array()?);
        usize::try_from(n).map_err(|_| "Longitud NBT negativa.".to_string())
    }

    fn string(&mut self) -> Result<String, String> {
        let n = u16::from_be_bytes(self.array()?) as usize;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }

    fn payload(&mut self, id: u8, depth: usize) -> Result<Tag, String> {
        if depth > 512 {
            return Err("NBT demasiado anidado.".into());
        }
        Ok(match id {
            1 => Tag::Byte(i8::from_be_bytes(self.array()?)),
            2 => Tag::Short(i16::from_be_bytes(self.array()?)),
            3 => Tag::Int(i32::from_be_bytes(self.array()?)),
            4 => Tag::Long(i64::from_be_bytes(self.array()?)),
            5 => Tag::Float(f32::from_be_bytes(self.array()?)),
            6 => Tag::Double(f64::from_be_bytes(self.array()?)),
            7 => {
                let n = self.len()?;
                Tag::ByteArray(self.take(n)?.to_vec())
            }
            8 => Tag::String(self.string()?),
            9 => {
                let element = self.array::<1>()?[0];
                let n = self.len()?;
                let mut items = Vec::with_capacity(n.min(1024));
                for _ in 0..n {
                    items.push(self.payload(element, depth + 1)?);
                }
                Tag::List(element, items)
            }
            10 => {
                let mut tags = Vec::new();
                loop {
                    let tag_id = self.array::<1>()?[0];
                    if tag_id == 0 {
                        break;
                    }
                    let name = self.string()?;
                    tags.push((name, self.payload(tag_id, depth + 1)?));
                }
                Tag::Compound(tags)
            }
            11 => {
                let n = self.len()?;
                Tag::IntArray((0..n).map(|_| Ok(i32::from_be_bytes(self.array()?))).collect::<Result<_, String>>()?)
            }
            12 => {
                let n = self.len()?;
                Tag::LongArray((0..n).map(|_| Ok(i64::from_be_bytes(self.array()?))).collect::<Result<_, String>>()?)
            }
            other => return Err(format!("Tipo de tag NBT desconocido: 0x{other:x}")),
        })
    }
}

/// `(nombre de la raíz, raíz)`.
pub fn parse(buf: &[u8]) -> Result<(String, Tag), String> {
    let mut r = Reader { buf, pos: 0 };
    let id = r.array::<1>()?[0];
    let name = r.string()?;
    Ok((name, r.payload(id, 0)?))
}

fn write_string(out: &mut Vec<u8>, s: &str) {
    out.extend((s.len() as u16).to_be_bytes());
    out.extend(s.as_bytes());
}

fn write_payload(out: &mut Vec<u8>, tag: &Tag) {
    match tag {
        Tag::Byte(v) => out.extend(v.to_be_bytes()),
        Tag::Short(v) => out.extend(v.to_be_bytes()),
        Tag::Int(v) => out.extend(v.to_be_bytes()),
        Tag::Long(v) => out.extend(v.to_be_bytes()),
        Tag::Float(v) => out.extend(v.to_be_bytes()),
        Tag::Double(v) => out.extend(v.to_be_bytes()),
        Tag::ByteArray(v) => {
            out.extend((v.len() as i32).to_be_bytes());
            out.extend(v);
        }
        Tag::String(s) => write_string(out, s),
        Tag::List(element, items) => {
            out.push(*element);
            out.extend((items.len() as i32).to_be_bytes());
            items.iter().for_each(|i| write_payload(out, i));
        }
        Tag::Compound(tags) => {
            for (name, t) in tags {
                out.push(t.id());
                write_string(out, name);
                write_payload(out, t);
            }
            out.push(0);
        }
        Tag::IntArray(v) => {
            out.extend((v.len() as i32).to_be_bytes());
            v.iter().for_each(|i| out.extend(i.to_be_bytes()));
        }
        Tag::LongArray(v) => {
            out.extend((v.len() as i32).to_be_bytes());
            v.iter().for_each(|i| out.extend(i.to_be_bytes()));
        }
    }
}

pub fn write(name: &str, root: &Tag) -> Vec<u8> {
    let mut out = vec![root.id()];
    write_string(&mut out, name);
    write_payload(&mut out, root);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ida_y_vuelta_de_todos_los_tipos() {
        let root = Tag::Compound(vec![
            ("b".into(), Tag::Byte(-3)),
            ("s".into(), Tag::Short(-300)),
            ("i".into(), Tag::Int(70000)),
            ("l".into(), Tag::Long(-9_000_000_000)),
            ("f".into(), Tag::Float(1.5)),
            ("d".into(), Tag::Double(-2.25)),
            ("ba".into(), Tag::ByteArray(vec![1, 2, 255])),
            ("str".into(), Tag::String("ñandú ✓".into())),
            ("list".into(), Tag::List(8, vec![Tag::String("a".into()), Tag::String("b".into())])),
            ("vacia".into(), Tag::List(0, vec![])),
            ("c".into(), Tag::Compound(vec![("x".into(), Tag::Int(1))])),
            ("ia".into(), Tag::IntArray(vec![1, -1])),
            ("la".into(), Tag::LongArray(vec![i64::MAX, i64::MIN])),
        ]);
        let bytes = write("", &root);
        let (name, back) = parse(&bytes).unwrap();
        assert_eq!((name.as_str(), &back), ("", &root));
        assert_eq!(write(&name, &back), bytes);
        assert!(parse(&bytes[..bytes.len() - 3]).is_err());
        assert!(parse(&[10, 0, 0, 99, 0, 0]).is_err());
    }

    #[test]
    fn get_set_conservan_el_orden() {
        let mut c = Tag::Compound(vec![("a".into(), Tag::Int(1)), ("b".into(), Tag::Byte(2))]);
        c.set("a", Tag::String("x".into()));
        c.set("z", Tag::Byte(9));
        assert_eq!(c, Tag::Compound(vec![("a".into(), Tag::String("x".into())), ("b".into(), Tag::Byte(2)), ("z".into(), Tag::Byte(9))]));
        assert_eq!(c.get("b").and_then(Tag::as_f64), Some(2.0));
        assert!(c.get("nada").is_none());
    }
}
