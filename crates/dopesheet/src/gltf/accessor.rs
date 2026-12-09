use alloc::{borrow::Cow, format, vec::Vec};

use serde::Deserialize;

use super::{BufferResolver, GltfError, Result, base64, invalid, within_limit};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Buffer<'a> {
    #[serde(borrow)]
    uri: Cow<'a, str>,
    byte_length: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BufferView {
    buffer: usize,
    #[serde(default)]
    byte_offset: usize,
    byte_length: usize,
    byte_stride: Option<usize>,
    target: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Accessor {
    buffer_view: Option<usize>,
    byte_offset: Option<usize>,
    component_type: u16,
    count: usize,
    #[serde(rename = "type")]
    kind: ElementType,
    #[serde(default)]
    normalized: bool,
    sparse: Option<Sparse>,
}

#[derive(Debug, Deserialize)]
struct Sparse {
    count: usize,
    indices: SparseIndices,
    values: SparseValues,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SparseIndices {
    buffer_view: usize,
    #[serde(default)]
    byte_offset: usize,
    component_type: u16,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SparseValues {
    buffer_view: usize,
    #[serde(default)]
    byte_offset: usize,
}

#[derive(Clone, Copy, Debug, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
pub(super) enum ElementType {
    Scalar,
    Vec2,
    Vec3,
    Vec4,
    Mat2,
    Mat3,
    Mat4,
}

impl ElementType {
    fn dimensions(self) -> (usize, usize) {
        // Column count and components per column. Matrix columns start on 4-byte boundaries.
        match self {
            Self::Scalar => (1, 1),
            Self::Vec2 => (1, 2),
            Self::Vec3 => (1, 3),
            Self::Vec4 => (1, 4),
            Self::Mat2 => (2, 2),
            Self::Mat3 => (3, 3),
            Self::Mat4 => (4, 4),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Component {
    I8,
    U8,
    I16,
    U16,
    U32,
    F32,
}

impl Component {
    fn parse(id: u16, path: &str) -> Result<Self> {
        match id {
            5120 => Ok(Self::I8),
            5121 => Ok(Self::U8),
            5122 => Ok(Self::I16),
            5123 => Ok(Self::U16),
            5125 => Ok(Self::U32),
            5126 => Ok(Self::F32),
            _ => Err(invalid(path, "unsupported accessor componentType")),
        }
    }

    fn width(self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::U32 | Self::F32 => 4,
        }
    }

    fn read(self, bytes: &[u8], normalized: bool) -> f64 {
        let (value, max) = match self {
            Self::I8 => (f64::from(i8::from_le_bytes([bytes[0]])), 127.0),
            Self::U8 => (f64::from(bytes[0]), 255.0),
            Self::I16 => (f64::from(i16::from_le_bytes([bytes[0], bytes[1]])), 32767.0),
            Self::U16 => (f64::from(u16::from_le_bytes([bytes[0], bytes[1]])), 65535.0),
            Self::U32 => return f64::from(le_u32(bytes)),
            Self::F32 => return f64::from(f32::from_bits(le_u32(bytes))),
        };
        if normalized {
            (value / max).max(-1.0)
        } else {
            value
        }
    }

    fn sparse_index(self, bytes: &[u8]) -> u32 {
        match self {
            Self::U8 => u32::from(bytes[0]),
            Self::U16 => u32::from(u16::from_le_bytes([bytes[0], bytes[1]])),
            Self::U32 => le_u32(bytes),
            _ => unreachable!("validated sparse index component"),
        }
    }
}

fn le_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

#[derive(Clone, Copy, Debug)]
struct Layout {
    component_width: usize,
    element_alignment: usize,
    element_bytes: usize,
    packed_stride: usize,
}

impl Layout {
    fn new(kind: ElementType, component: Component) -> Self {
        let (columns, rows) = kind.dimensions();
        let width = component.width();
        let column_bytes = rows * width;
        let (alignment, column_stride) = if columns == 1 {
            (width, column_bytes)
        } else {
            (4, column_bytes.next_multiple_of(4))
        };
        Self {
            component_width: width,
            element_alignment: alignment,
            // The final column's trailing padding may be omitted at the end of a view.
            element_bytes: (columns - 1) * column_stride + column_bytes,
            packed_stride: columns * column_stride,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct View<'a> {
    bytes: &'a [u8],
    offset: usize,
    stride: Option<usize>,
    target: Option<u32>,
}

impl<'a> View<'a> {
    fn elements(
        self,
        offset: usize,
        count: usize,
        layout: Layout,
        path: &str,
    ) -> Result<Elements<'a>> {
        let absolute_offset = self
            .offset
            .checked_add(offset)
            .ok_or_else(|| invalid(path, "accessor byte offset overflows"))?;
        if !offset.is_multiple_of(layout.component_width)
            || !absolute_offset.is_multiple_of(layout.element_alignment)
        {
            return Err(invalid(path, "unaligned accessor offset"));
        }
        let stride = self.stride.unwrap_or(layout.packed_stride);
        if stride < layout.packed_stride || !stride.is_multiple_of(layout.element_alignment) {
            return Err(invalid(
                path,
                "byteStride does not fit the accessor element",
            ));
        }
        let end = (count - 1)
            .checked_mul(stride)
            .and_then(|span| span.checked_add(layout.element_bytes))
            .and_then(|size| offset.checked_add(size))
            .ok_or_else(|| invalid(path, "accessor byte range overflows"))?;
        let bytes = self
            .bytes
            .get(offset..end)
            .ok_or_else(|| invalid(path, "accessor exceeds its bufferView"))?;
        Ok(Elements {
            bytes,
            count,
            stride,
            element_bytes: layout.element_bytes,
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct Elements<'a> {
    bytes: &'a [u8],
    count: usize,
    stride: usize,
    element_bytes: usize,
}

impl<'a> Elements<'a> {
    fn get(self, index: usize) -> &'a [u8] {
        let start = index * self.stride;
        &self.bytes[start..start + self.element_bytes]
    }

    fn validate_floats(self, path: &str) -> Result<()> {
        for index in 0..self.count {
            if self
                .get(index)
                .as_chunks::<4>()
                .0
                .iter()
                .any(|&bytes| !f32::from_le_bytes(bytes).is_finite())
            {
                return Err(invalid(path, "accessor contains a non-finite float"));
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
struct SparseData<'a> {
    indices: Elements<'a>,
    values: Elements<'a>,
    component: Component,
}

impl<'a> SparseData<'a> {
    fn index(&self, slot: usize) -> u32 {
        self.component.sparse_index(self.indices.get(slot))
    }

    fn get(&self, index: usize) -> Option<&'a [u8]> {
        let index = u32::try_from(index).ok()?;
        let mut lo = 0;
        let mut hi = self.indices.count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.index(mid).cmp(&index) {
                core::cmp::Ordering::Less => lo = mid + 1,
                core::cmp::Ordering::Greater => hi = mid,
                core::cmp::Ordering::Equal => return Some(self.values.get(mid)),
            }
        }
        None
    }
}

#[derive(Debug)]
pub(super) struct AccessorData<'a> {
    base: Option<Elements<'a>>,
    sparse: Option<SparseData<'a>>,
    count: usize,
    kind: ElementType,
    component: Component,
    normalized: bool,
}

impl AccessorData<'_> {
    pub(super) fn count(&self) -> usize {
        self.count
    }

    pub(super) fn has_format(&self, kind: ElementType, allow_normalized: bool) -> bool {
        self.kind == kind
            && (self.component == Component::F32 || (allow_normalized && self.normalized))
    }

    pub(super) fn sample<const N: usize>(&self, index: usize) -> [f64; N] {
        let element = self
            .sparse
            .as_ref()
            .and_then(|patch| patch.get(index))
            .or_else(|| self.base.map(|base| base.get(index)));
        element.map_or([0.0; N], |bytes| {
            core::array::from_fn(|component| {
                self.component.read(
                    &bytes[component * self.component.width()..],
                    self.normalized,
                )
            })
        })
    }
}

pub(super) fn load_buffers<'a>(
    buffers: &[Buffer<'_>],
    resolver: &'a dyn BufferResolver,
    limit: usize,
) -> Result<Vec<Cow<'a, [u8]>>> {
    let mut declared = 0_usize;
    for (index, buffer) in buffers.iter().enumerate() {
        if buffer.byte_length == 0 || buffer.uri.is_empty() {
            return Err(invalid(
                &format!("$.buffers[{index}]"),
                "buffer needs a URI and a positive byteLength",
            ));
        }
        declared = within_limit(
            declared.checked_add(buffer.byte_length),
            limit,
            "buffer bytes",
        )?;
    }
    let mut remaining = limit;
    let mut loaded = Vec::new();
    loaded
        .try_reserve_exact(buffers.len())
        .map_err(|_| GltfError::AllocationFailed)?;
    for (index, buffer) in buffers.iter().enumerate() {
        let path = format!("$.buffers[{index}]");
        declared -= buffer.byte_length;
        let available = remaining - declared;
        let bytes = if buffer.uri.starts_with("data:") {
            Cow::Owned(base64::decode(
                &buffer.uri,
                &path,
                buffer.byte_length,
                available,
            )?)
        } else {
            resolver.resolve(&buffer.uri)?
        };
        within_limit(Some(bytes.len()), available, "buffer bytes")?;
        if bytes.len() < buffer.byte_length {
            return Err(invalid(&path, "resolved buffer is shorter than byteLength"));
        }
        remaining -= bytes.len();
        loaded.push(bytes);
    }
    Ok(loaded)
}

pub(super) fn validate<'a>(
    accessors: &[Accessor],
    views: &[BufferView],
    buffers: &[Buffer<'_>],
    bytes: &'a [Cow<'_, [u8]>],
) -> Result<Vec<AccessorData<'a>>> {
    let views = views
        .iter()
        .enumerate()
        .map(|(index, view)| {
            let path = format!("$.bufferViews[{index}]");
            let buffer = buffers
                .get(view.buffer)
                .ok_or_else(|| invalid(&path, "missing buffer"))?;
            let end = view
                .byte_offset
                .checked_add(view.byte_length)
                .filter(|&end| end <= buffer.byte_length && view.byte_length > 0)
                .ok_or_else(|| {
                    invalid(&path, "bufferView exceeds buffer byteLength or is empty")
                })?;
            if view
                .byte_stride
                .is_some_and(|stride| !(4..=252).contains(&stride) || !stride.is_multiple_of(4))
            {
                return Err(invalid(
                    &path,
                    "byteStride must be a multiple of four in 4..=252",
                ));
            }
            if view
                .target
                .is_some_and(|target| !matches!(target, 34962 | 34963))
            {
                return Err(invalid(&path, "invalid bufferView target"));
            }
            Ok(View {
                bytes: &bytes[view.buffer][view.byte_offset..end],
                offset: view.byte_offset,
                stride: view.byte_stride,
                target: view.target,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    accessors
        .iter()
        .enumerate()
        .map(|(index, accessor)| validate_accessor(accessor, &views, index))
        .collect()
}

fn validate_accessor<'a>(
    accessor: &Accessor,
    views: &[View<'a>],
    index: usize,
) -> Result<AccessorData<'a>> {
    let path = format!("$.accessors[{index}]");
    let component = Component::parse(accessor.component_type, &path)?;
    let layout = Layout::new(accessor.kind, component);
    if accessor.count == 0 {
        return Err(invalid(&path, "accessor count must be positive"));
    }
    if accessor.normalized && matches!(component, Component::F32 | Component::U32) {
        return Err(invalid(&path, "componentType cannot be normalized"));
    }
    let base = if let Some(view) = accessor.buffer_view {
        let view = views
            .get(view)
            .ok_or_else(|| invalid(&path, "missing bufferView"))?;
        Some(view.elements(
            accessor.byte_offset.unwrap_or_default(),
            accessor.count,
            layout,
            &path,
        )?)
    } else {
        if accessor.byte_offset.is_some() {
            return Err(invalid(&path, "byteOffset requires a bufferView"));
        }
        None
    };
    let sparse = accessor
        .sparse
        .as_ref()
        .map(|patch| {
            if patch.count == 0 || patch.count > accessor.count {
                return Err(invalid(
                    &path,
                    "sparse count must be positive and fit the accessor",
                ));
            }
            validate_sparse(patch, views, layout, accessor.count, &path)
        })
        .transpose()?;
    if component == Component::F32 {
        for elements in base
            .into_iter()
            .chain(sparse.as_ref().map(|patch| patch.values))
        {
            elements.validate_floats(&path)?;
        }
    }
    Ok(AccessorData {
        base,
        sparse,
        count: accessor.count,
        kind: accessor.kind,
        component,
        normalized: accessor.normalized,
    })
}

fn validate_sparse<'a>(
    sparse: &Sparse,
    views: &[View<'a>],
    layout: Layout,
    accessor_count: usize,
    path: &str,
) -> Result<SparseData<'a>> {
    let path = format!("{path}.sparse");
    let packed_view = |index| {
        views
            .get(index)
            .copied()
            .filter(|view: &View<'_>| view.stride.is_none() && view.target.is_none())
            .ok_or_else(|| {
                invalid(
                    &path,
                    "sparse data requires an unstrided bufferView without a target",
                )
            })
    };
    let component = Component::parse(sparse.indices.component_type, &path)?;
    if !matches!(component, Component::U8 | Component::U16 | Component::U32) {
        return Err(invalid(
            &path,
            "sparse index componentType must be unsigned",
        ));
    }
    let indices = packed_view(sparse.indices.buffer_view)?.elements(
        sparse.indices.byte_offset,
        sparse.count,
        Layout::new(ElementType::Scalar, component),
        &path,
    )?;
    let values = packed_view(sparse.values.buffer_view)?.elements(
        sparse.values.byte_offset,
        sparse.count,
        layout,
        &path,
    )?;
    let patch = SparseData {
        indices,
        values,
        component,
    };
    let mut previous = None;
    for slot in 0..sparse.count {
        let index = patch.index(slot);
        if usize::try_from(index).map_or(true, |index| index >= accessor_count)
            || previous.is_some_and(|previous| previous >= index)
        {
            return Err(invalid(
                &path,
                "sparse indices must be in range and strictly increasing",
            ));
        }
        previous = Some(index);
    }
    Ok(patch)
}
