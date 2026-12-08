use std::collections::{HashMap, HashSet};

const ONNX_TENSOR_UINT8: u64 = 2;
const ONNX_TENSOR_INT8: u64 = 3;

struct Field<'a> {
    num: u32,
    wire_type: u8,
    raw: &'a [u8],
    payload: &'a [u8],
    varint: u64,
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        let b = *buf.get(*pos)?;
        *pos += 1;
        if shift >= 64 || (shift == 63 && b > 1) {
            return None;
        }
        val |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            return Some(val);
        }
        shift += 7;
    }
}

fn varint_len(mut val: u64) -> usize {
    if val == 0 {
        return 1;
    }
    let mut len = 0usize;
    while val != 0 {
        val >>= 7;
        len += 1;
    }
    len
}

fn tag_len(field: u32, wire_type: u8) -> usize {
    varint_len(((field as u64) << 3) | (wire_type as u64))
}

fn ld_len(field: u32, payload_len: usize) -> usize {
    tag_len(field, 2) + varint_len(payload_len as u64) + payload_len
}

fn write_varint(out: &mut Vec<u8>, mut val: u64) {
    loop {
        let byte = (val & 0x7f) as u8;
        val >>= 7;
        if val == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn write_tag(out: &mut Vec<u8>, field: u32, wire_type: u8) {
    write_varint(out, ((field as u64) << 3) | (wire_type as u64));
}

fn write_ld(out: &mut Vec<u8>, field: u32, payload: &[u8]) {
    write_tag(out, field, 2);
    write_varint(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

fn parse_fields(buf: &[u8]) -> Option<Vec<Field<'_>>> {
    let mut fields = Vec::new();
    let mut pos = 0usize;
    while pos < buf.len() {
        let start = pos;
        let tag = read_varint(buf, &mut pos)?;
        let num = u32::try_from(tag >> 3).ok()?;
        let wire_type = (tag & 0x07) as u8;
        if num == 0 {
            return None;
        }
        let (payload, varint) = match wire_type {
            0 => (&[][..], read_varint(buf, &mut pos)?),
            1 => {
                let end = pos.checked_add(8)?;
                if end > buf.len() {
                    return None;
                }
                pos = end;
                (&[][..], 0)
            }
            2 => {
                let len = usize::try_from(read_varint(buf, &mut pos)?).ok()?;
                let end = pos.checked_add(len)?;
                let slice = buf.get(pos..end)?;
                pos = end;
                (slice, 0)
            }
            5 => {
                let end = pos.checked_add(4)?;
                if end > buf.len() {
                    return None;
                }
                pos = end;
                (&[][..], 0)
            }
            _ => return None,
        };
        fields.push(Field {
            num,
            wire_type,
            raw: &buf[start..pos],
            payload,
            varint,
        });
    }
    Some(fields)
}

fn str_field<'a>(field: &Field<'a>) -> Option<&'a str> {
    (field.wire_type == 2)
        .then(|| std::str::from_utf8(field.payload).ok())
        .flatten()
}

fn tensor_name<'a>(fields: &[Field<'a>]) -> Option<&'a str> {
    fields
        .iter()
        .find(|f| f.num == 8)
        .and_then(|f| str_field(f))
}

fn tensor_data_type(fields: &[Field<'_>]) -> Option<u64> {
    fields
        .iter()
        .find(|f| f.num == 2 && f.wire_type == 0)
        .map(|f| f.varint)
}

fn tensor_int32_values(fields: &[Field<'_>]) -> Option<Vec<i32>> {
    let mut vals = Vec::new();
    for f in fields.iter().filter(|f| f.num == 5) {
        match f.wire_type {
            0 => vals.push((f.varint as u32) as i32),
            2 => {
                let mut p = 0;
                while p < f.payload.len() {
                    vals.push((read_varint(f.payload, &mut p)? as u32) as i32);
                }
            }
            _ => return None,
        }
    }
    Some(vals)
}

fn tensor_raw_data<'a>(fields: &[Field<'a>]) -> Option<&'a [u8]> {
    fields
        .iter()
        .find(|f| f.num == 9 && f.wire_type == 2)
        .map(|f| f.payload)
}

struct NodeRef<'a> {
    op_type: &'a str,
    inputs: Vec<&'a str>,
}

fn parse_node_ref<'a>(fields: &[Field<'a>]) -> Option<NodeRef<'a>> {
    let mut op_type = "";
    let mut inputs = Vec::new();
    for f in fields {
        match f.num {
            1 => inputs.push(str_field(f)?),
            4 => op_type = str_field(f)?,
            _ => {}
        }
    }
    Some(NodeRef { op_type, inputs })
}

fn count_graph_refs<'a>(fields: &[Field<'a>], refs: &mut HashMap<&'a str, usize>) -> Option<()> {
    for f in fields {
        if f.num == 1 && f.wire_type == 2 {
            for nf in parse_fields(f.payload)? {
                if nf.num == 1 && nf.wire_type == 2 {
                    *refs.entry(str_field(&nf)?).or_default() += 1;
                } else if nf.num == 5 && nf.wire_type == 2 {
                    for af in parse_fields(nf.payload)? {
                        if (af.num == 6 || af.num == 8) && af.wire_type == 2 {
                            count_graph_refs(&parse_fields(af.payload)?, refs)?;
                        }
                    }
                }
            }
        } else if f.num == 12 && f.wire_type == 2 {
            for vf in parse_fields(f.payload)? {
                if vf.num == 1 && vf.wire_type == 2 {
                    *refs.entry(str_field(&vf)?).or_default() += 1;
                }
            }
        }
    }
    Some(())
}

fn rebuild_zero_point_u8_to_s8(payload: &[u8]) -> Option<Vec<u8>> {
    let fields = parse_fields(payload)?;
    let new_raw: Vec<u8> = if let Some(raw) = tensor_raw_data(&fields) {
        raw.iter().map(|&b| b ^ 0x80).collect()
    } else {
        tensor_int32_values(&fields)?
            .into_iter()
            .map(|v| (v as u8) ^ 0x80)
            .collect()
    };
    let mut out = Vec::with_capacity(payload.len() + 8);
    for f in &fields {
        if matches!(f.num, 2 | 5 | 9) {
            continue;
        }
        out.extend_from_slice(f.raw);
    }
    write_tag(&mut out, 2, 0);
    write_varint(&mut out, ONNX_TENSOR_INT8);
    write_ld(&mut out, 9, &new_raw);
    Some(out)
}

/// ЗАЧЕМ: на x86-64/ARM64 ORT лучше оптимизирует MatMulInteger с INT8-весами (U8S8),
/// тогда как U8U8 на части графов упирается в медленные ядра переполнения.
pub(crate) fn patch_matmul_u8_to_s8(bytes: &[u8]) -> Option<Vec<u8>> {
    let model_fields = parse_fields(bytes)?;
    let mut graphs = model_fields
        .iter()
        .filter(|f| f.num == 7 && f.wire_type == 2);
    let graph_field = graphs.next()?;
    if graphs.next().is_some() {
        return None;
    }

    let graph_fields = parse_fields(graph_field.payload)?;
    let mut refs: HashMap<&str, usize> = HashMap::new();
    count_graph_refs(&graph_fields, &mut refs)?;

    let mut inits: HashMap<&str, usize> = HashMap::new();
    let mut dup_inits: HashSet<&str> = HashSet::new();
    for (idx, f) in graph_fields.iter().enumerate() {
        if f.num == 5 && f.wire_type == 2 {
            let tf = parse_fields(f.payload)?;
            if let Some(name) = tensor_name(&tf) {
                if inits.insert(name, idx).is_some() {
                    dup_inits.insert(name);
                }
            }
        }
    }

    let mut weight_patches: HashMap<usize, (usize, Vec<Field<'_>>)> = HashMap::new();
    let mut zp_rebuilt: HashMap<usize, Vec<u8>> = HashMap::new();
    for f in &graph_fields {
        if f.num != 1 || f.wire_type != 2 {
            continue;
        }
        let nf = parse_fields(f.payload)?;
        let node = parse_node_ref(&nf)?;
        if node.op_type != "MatMulInteger" || node.inputs.len() < 4 {
            continue;
        }
        let b_name = node.inputs[1];
        let bzp_name = node.inputs[3];
        if b_name == bzp_name
            || dup_inits.contains(b_name)
            || dup_inits.contains(bzp_name)
            || refs.get(b_name) != Some(&1)
            || refs.get(bzp_name) != Some(&1)
        {
            continue;
        }
        let (Some(&b_idx), Some(&bzp_idx)) = (inits.get(b_name), inits.get(bzp_name)) else {
            continue;
        };
        let bf = parse_fields(graph_fields[b_idx].payload)?;
        let zpf = parse_fields(graph_fields[bzp_idx].payload)?;
        if tensor_data_type(&bf) != Some(ONNX_TENSOR_UINT8)
            || tensor_data_type(&zpf) != Some(ONNX_TENSOR_UINT8)
        {
            continue;
        }
        let b_has_raw = tensor_raw_data(&bf).is_some_and(|r| !r.is_empty());
        let zp_has_raw = tensor_raw_data(&zpf).is_some_and(|r| !r.is_empty());
        let zp_has_i32 = !zp_has_raw && !tensor_int32_values(&zpf)?.is_empty();
        if !b_has_raw || (!zp_has_raw && !zp_has_i32) {
            continue;
        }
        let weight_len: usize = bf
            .iter()
            .map(|tf| {
                if tf.num == 2 && tf.wire_type == 0 {
                    tag_len(2, 0) + varint_len(ONNX_TENSOR_INT8)
                } else if tf.num == 9 && tf.wire_type == 2 {
                    ld_len(9, tf.payload.len())
                } else {
                    tf.raw.len()
                }
            })
            .sum();
        weight_patches.insert(b_idx, (weight_len, bf));
        zp_rebuilt.insert(
            bzp_idx,
            rebuild_zero_point_u8_to_s8(graph_fields[bzp_idx].payload)?,
        );
    }

    if weight_patches.is_empty() {
        return None;
    }

    // Однопроходная запись с предрасчётом размеров исключает лишние копии сотен мегабайт весов.
    let new_graph_len: usize = graph_fields
        .iter()
        .enumerate()
        .map(|(idx, f)| {
            if let Some(zp) = zp_rebuilt.get(&idx) {
                ld_len(5, zp.len())
            } else if let Some((weight_len, _)) = weight_patches.get(&idx) {
                ld_len(5, *weight_len)
            } else {
                f.raw.len()
            }
        })
        .sum();
    let out_len: usize = model_fields
        .iter()
        .map(|f| {
            if f.num == 7 && f.wire_type == 2 {
                ld_len(7, new_graph_len)
            } else {
                f.raw.len()
            }
        })
        .sum();

    let mut out = Vec::with_capacity(out_len);
    for f in &model_fields {
        if f.num == 7 && f.wire_type == 2 {
            write_tag(&mut out, 7, 2);
            write_varint(&mut out, new_graph_len as u64);
            for (idx, gf) in graph_fields.iter().enumerate() {
                if let Some(zp) = zp_rebuilt.get(&idx) {
                    write_ld(&mut out, 5, zp);
                } else if let Some((weight_len, bf)) = weight_patches.get(&idx) {
                    write_tag(&mut out, 5, 2);
                    write_varint(&mut out, *weight_len as u64);
                    for tf in bf {
                        if tf.num == 2 && tf.wire_type == 0 {
                            write_tag(&mut out, 2, 0);
                            write_varint(&mut out, ONNX_TENSOR_INT8);
                        } else if tf.num == 9 && tf.wire_type == 2 {
                            write_tag(&mut out, 9, 2);
                            write_varint(&mut out, tf.payload.len() as u64);
                            let start = out.len();
                            out.extend_from_slice(tf.payload);
                            for b in &mut out[start..] {
                                *b ^= 0x80;
                            }
                        } else {
                            out.extend_from_slice(tf.raw);
                        }
                    }
                } else {
                    out.extend_from_slice(gf.raw);
                }
            }
        } else {
            out.extend_from_slice(f.raw);
        }
    }
    debug_assert_eq!(out.len(), out_len);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_tensor(
        name: &str,
        dims: &[usize],
        data_type: u64,
        int32_vals: &[i32],
        raw: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        for &d in dims {
            write_tag(&mut out, 1, 0);
            write_varint(&mut out, d as u64);
        }
        write_tag(&mut out, 2, 0);
        write_varint(&mut out, data_type);
        for &iv in int32_vals {
            write_tag(&mut out, 5, 0);
            write_varint(&mut out, (iv as u32) as u64);
        }
        write_ld(&mut out, 8, name.as_bytes());
        if !raw.is_empty() {
            write_ld(&mut out, 9, raw);
        }
        out
    }

    fn encode_packed_zp_tensor(name: &str, dims: &[usize], vals: &[i32]) -> Vec<u8> {
        let mut packed = Vec::new();
        for &v in vals {
            write_varint(&mut packed, (v as u32) as u64);
        }
        let mut out = Vec::new();
        for &d in dims {
            write_tag(&mut out, 1, 0);
            write_varint(&mut out, d as u64);
        }
        write_tag(&mut out, 2, 0);
        write_varint(&mut out, ONNX_TENSOR_UINT8);
        write_ld(&mut out, 5, &packed);
        write_ld(&mut out, 8, name.as_bytes());
        out
    }

    fn encode_node(
        op: &str,
        name: &str,
        inputs: &[&str],
        outputs: &[&str],
        attrs: &[&[u8]],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        for i in inputs {
            write_ld(&mut out, 1, i.as_bytes());
        }
        for o in outputs {
            write_ld(&mut out, 2, o.as_bytes());
        }
        if !name.is_empty() {
            write_ld(&mut out, 3, name.as_bytes());
        }
        write_ld(&mut out, 4, op.as_bytes());
        for a in attrs {
            write_ld(&mut out, 5, a);
        }
        out
    }

    fn encode_graph(nodes: &[Vec<u8>], inits: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        for n in nodes {
            write_ld(&mut out, 1, n);
        }
        for i in inits {
            write_ld(&mut out, 5, i);
        }
        out
    }

    fn encode_model(graph: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        write_tag(&mut out, 1, 0);
        write_varint(&mut out, 8);
        write_ld(&mut out, 7, graph);
        out
    }

    #[test]
    fn matmul_u8_to_s8_rewrites_unshared_and_skips_shared() {
        let n1 = encode_node(
            "MatMulInteger",
            "mm1",
            &["a1", "w1", "azp", "zp1"],
            &["o1"],
            &[],
        );
        let n2 = encode_node(
            "MatMulInteger",
            "mm2",
            &["a2", "w_shared", "azp", "zp2"],
            &["o2"],
            &[],
        );
        let n3 = encode_node("Identity", "id", &["w_shared"], &["o3"], &[]);

        let w1 = encode_tensor("w1", &[2, 2], ONNX_TENSOR_UINT8, &[], &[0, 128, 255, 1]);
        let zp1 = encode_tensor("zp1", &[], ONNX_TENSOR_UINT8, &[128], &[]);
        let w_shared = encode_tensor(
            "w_shared",
            &[2, 2],
            ONNX_TENSOR_UINT8,
            &[],
            &[10, 20, 30, 40],
        );
        let zp2 = encode_tensor("zp2", &[], ONNX_TENSOR_UINT8, &[130], &[]);

        let model = encode_model(&encode_graph(&[n1, n2, n3], &[w1, zp1, w_shared, zp2]));
        let patched = patch_matmul_u8_to_s8(&model).expect("patched");

        let mf = parse_fields(&patched).unwrap();
        let gf = parse_fields(mf.iter().find(|f| f.num == 7).unwrap().payload).unwrap();
        let mut seen = HashMap::new();
        for f in gf.iter().filter(|f| f.num == 5) {
            let tf = parse_fields(f.payload).unwrap();
            let name = tensor_name(&tf).unwrap().to_string();
            let dt = tensor_data_type(&tf).unwrap();
            let raw = tensor_raw_data(&tf).map(|r| r.to_vec()).unwrap_or_default();
            let i32s = tensor_int32_values(&tf).unwrap();
            seen.insert(name, (dt, raw, i32s));
        }

        assert_eq!(
            seen["w1"],
            (ONNX_TENSOR_INT8, vec![0x80, 0x00, 0x7f, 0x81], vec![])
        );
        assert_eq!(seen["zp1"], (ONNX_TENSOR_INT8, vec![0x00], vec![]));
        assert_eq!(
            seen["w_shared"],
            (ONNX_TENSOR_UINT8, vec![10, 20, 30, 40], vec![])
        );
        assert_eq!(seen["zp2"], (ONNX_TENSOR_UINT8, vec![], vec![130]));
    }

    #[test]
    fn matmul_u8_to_s8_rewrites_packed_int32_zero_point() {
        let n1 = encode_node(
            "MatMulInteger",
            "mm1",
            &["a1", "w1", "azp", "zp_low"],
            &["o1"],
            &[],
        );
        let n2 = encode_node(
            "MatMulInteger",
            "mm2",
            &["a2", "w2", "azp", "zp_hi"],
            &["o2"],
            &[],
        );
        let w1 = encode_tensor("w1", &[1, 2], ONNX_TENSOR_UINT8, &[], &[0, 255]);
        let w2 = encode_tensor("w2", &[1, 2], ONNX_TENSOR_UINT8, &[], &[127, 128]);
        let zp_low = encode_packed_zp_tensor("zp_low", &[], &[42]);
        let zp_hi = encode_packed_zp_tensor("zp_hi", &[3], &[127, 128, 255]);

        let model = encode_model(&encode_graph(&[n1, n2], &[w1, zp_low, w2, zp_hi]));
        let patched = patch_matmul_u8_to_s8(&model).expect("patched");

        let mf = parse_fields(&patched).unwrap();
        let gf = parse_fields(mf.iter().find(|f| f.num == 7).unwrap().payload).unwrap();
        let mut seen = HashMap::new();
        for f in gf.iter().filter(|f| f.num == 5) {
            let tf = parse_fields(f.payload).unwrap();
            let name = tensor_name(&tf).unwrap().to_string();
            let dt = tensor_data_type(&tf).unwrap();
            let raw = tensor_raw_data(&tf).map(|r| r.to_vec()).unwrap_or_default();
            let i32s = tensor_int32_values(&tf).unwrap();
            seen.insert(name, (dt, raw, i32s));
        }

        assert_eq!(seen["w1"], (ONNX_TENSOR_INT8, vec![0x80, 0x7f], vec![]));
        assert_eq!(seen["w2"], (ONNX_TENSOR_INT8, vec![0xff, 0x00], vec![]));
        assert_eq!(seen["zp_low"], (ONNX_TENSOR_INT8, vec![42 ^ 0x80], vec![]));
        assert_eq!(
            seen["zp_hi"],
            (
                ONNX_TENSOR_INT8,
                vec![127 ^ 0x80, 128 ^ 0x80, 255 ^ 0x80],
                vec![]
            )
        );
    }

    #[test]
    fn matmul_u8_to_s8_returns_none_when_absent() {
        let n = encode_node("Add", "add", &["x", "y"], &["z"], &[]);
        let model = encode_model(&encode_graph(&[n], &[]));
        assert!(patch_matmul_u8_to_s8(&model).is_none());
    }
}
