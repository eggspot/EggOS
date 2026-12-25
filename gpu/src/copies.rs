//! Copies between memory and images that shaders of ours do: with another size, format or number
//! of samples, and all others where the GPU has nothing better.

use crate::builtin::{self, CONSTANT_BYTES, Fetching, Packing, Taken, Written, rows};
use crate::command::{
    Barrier, BindPoint, Blit, Command, Draw, ImagePart, LoadTarget, Rectangle, Rendering, Resolve,
    Target, TexelRows, Viewport,
};
use crate::device::{BlitKey, BlitSource, StepsKey};
use crate::driver::{GpuError, MemoryPlace};
use crate::format::{Format, Numbers};
use crate::image::{
    AS_IT_IS, Aspect, Beyond, Dimension, Filter, Float, Image, ImageView, Sampler, ViewShape,
};
use crate::recorder::{Recorder, set_table, words};
use alloc::boxed::Box;
use alloc::vec::Vec;

/// The format of whole numbers with the same bytes, which copies see images through.
const fn plain_format(bytes: u32) -> Option<Format> {
    match bytes {
        1 => Some(Format::R8Uint),
        2 => Some(Format::R16Uint),
        4 => Some(Format::R32Uint),
        8 => Some(Format::Rg32Uint),
        12 => Some(Format::Rgb32Uint),
        16 => Some(Format::Rgba32Uint),
        _ => None,
    }
}

const fn packing_of(format: Format, aspect: Aspect) -> Option<Packing> {
    Some(match aspect {
        Aspect::Stencil => Packing::Byte,
        Aspect::Depth => match format {
            Format::D16Unorm => Packing::Unorm16,
            Format::X8D24Unorm | Format::D24UnormS8Uint => Packing::Unorm24,
            _ => Packing::Float32,
        },
        Aspect::Colour => match format.bytes() {
            1 => Packing::Byte,
            2 => Packing::Half,
            4 => Packing::Words(1),
            8 => Packing::Words(2),
            12 => Packing::Words(3),
            16 => Packing::Words(4),
            _ => return None,
        },
    })
}

const fn written_of(aspect: Aspect) -> Written {
    match aspect {
        Aspect::Colour => Written::Unsigned,
        Aspect::Depth => Written::Depth,
        Aspect::Stencil => Written::Stencil,
    }
}

const fn numbers_written(format: Format, aspect: Aspect) -> Written {
    match (aspect, format.layout().numbers) {
        (Aspect::Depth, _) => Written::Depth,
        (Aspect::Stencil, _) => Written::Stencil,
        (Aspect::Colour, Numbers::Uint) => Written::Unsigned,
        (Aspect::Colour, Numbers::Sint) => Written::Signed,
        (Aspect::Colour, _) => Written::Float,
    }
}

/// How many numbers name a texel beside its layer.
const fn dimensions(shape: ViewShape) -> u8 {
    match shape {
        ViewShape::One => 1,
        ViewShape::Two | ViewShape::Cube => 2,
        ViewShape::Three => 3,
    }
}

/// A part of an image as copies see it: whole numbers, or its depth or stencil.
fn plain_view(part: &ImagePart) -> Result<ImageView, GpuError> {
    let description = &part.image.description;
    let format = match part.aspect {
        Aspect::Colour => plain_format(description.format.bytes())
            .ok_or(GpuError::Unsupported("a copy of this format"))?,
        _ => description.format,
    };
    let is_deep = description.dimension == Dimension::Three;
    Ok(ImageView {
        image: part.image,
        format,
        aspect: part.aspect,
        shape: match description.dimension {
            Dimension::One => ViewShape::One,
            Dimension::Two => ViewShape::Two,
            Dimension::Three => ViewShape::Three,
        },
        is_arrayed: !is_deep && description.layers > 1,
        first_level: part.level,
        levels: 1,
        first_layer: if is_deep { 0 } else { part.first_layer },
        layers: if is_deep { 1 } else { part.layers },
        sources: AS_IT_IS,
        least_level: Float::default(),
    })
}

/// One layer, or one slice of the depth, of a view as a target.
fn layer_target(view: ImageView, layer: u32) -> ImageView {
    ImageView {
        shape: match view.shape {
            ViewShape::One => ViewShape::One,
            _ => ViewShape::Two,
        },
        is_arrayed: false,
        first_layer: view.first_layer + layer,
        layers: 1,
        levels: 1,
        ..view
    }
}

/// The place and size of a copy in blocks of the image's format.
fn in_blocks(image: &Image, place: [u32; 3]) -> [u32; 3] {
    let [across, down] = image.description.format.layout().block;
    [place[0].div_ceil(across), place[1].div_ceil(down), place[2]]
}

/// A rectangle to draw on one layer of a target.
struct Rectangles {
    key: BlitKey,
    target: ImageView,
    /// Two corners on the target, in texels.
    to: [[i32; 2]; 2],
    /// Two corners of the source and its third number, as its shader wants them.
    from: [f32; 5],
    /// The push constants after those.
    more: Vec<u32>,
    entry: Option<u64>,
    keeps: bool,
}

impl Recorder {
    /// Whether a command is written with shaders of ours.
    pub(crate) fn is_written_out(&self, command: &Command) -> bool {
        !self.device().facts().copies_images
            && matches!(
                command,
                Command::CopyToImage { .. }
                    | Command::CopyFromImage { .. }
                    | Command::CopyImage { .. }
            )
    }

    pub(crate) fn write_copy(&mut self, command: &Command) -> Result<(), GpuError> {
        match *command {
            Command::CopyToImage { from, to, size } => self.to_image(from, &to, size),
            Command::CopyFromImage { from, to, size } => self.from_image(&from, to, size),
            Command::CopyImage { from, to, size } => self.between_images(&from, &to, size),
            _ => Ok(()),
        }
    }

    /// An entry for `view`, and one for a sampler after it, in a table of ours.
    fn entry(&mut self, view: &ImageView, sampler: &Sampler) -> Result<u64, GpuError> {
        let facts = self.device().facts();
        let sampler_at = facts
            .image_entry_bytes
            .next_multiple_of(facts.entry_alignment);
        let sampler_bytes = facts.sampler_entry_bytes;
        let bytes = u64::from(sampler_at + sampler_bytes);
        let alignment = u64::from(facts.entry_alignment);
        let mut image_entry = alloc::vec![0; facts.image_entry_bytes as usize];
        let mut sampler_entry = alloc::vec![0; sampler_bytes as usize];
        let driver = self.device().driver();
        driver.write_image_entry(view, false, &mut image_entry);
        driver.write_sampler_entry(sampler, &mut sampler_entry);
        let piece = self.scratch.piece(MemoryPlace::Tables, bytes, alignment)?;
        piece.write(0, &image_entry);
        piece.write(sampler_at.into(), &sampler_entry);
        Ok(piece.address())
    }

    fn sampler_at(&self) -> u32 {
        let facts = self.device().facts();
        facts
            .image_entry_bytes
            .next_multiple_of(facts.entry_alignment)
    }

    fn draw_rectangle(&mut self, own: Rectangles) -> Result<(), GpuError> {
        let pipeline = self.device().blit_pipeline(own.key)?;
        let [width, height, _] = own.target.size();
        let [first, second] = own.to;
        let area = Rectangle {
            x: first[0].min(second[0]).max(0),
            y: first[1].min(second[1]).max(0),
            width: first[0].abs_diff(second[0]),
            height: first[1].abs_diff(second[1]),
        };
        let target = Target {
            view: own.target,
            load: if own.keeps {
                LoadTarget::Keep
            } else {
                LoadTarget::Forget
            },
            is_kept: true,
            resolve: None,
        };
        let is_depth = own.target.aspect == Aspect::Depth;
        let is_stencil = own.target.aspect == Aspect::Stencil;
        self.commands
            .push(Command::BeginRendering(Box::new(Rendering {
                area: Rectangle {
                    x: 0,
                    y: 0,
                    width,
                    height,
                },
                layers: 1,
                view_mask: 0,
                colours: match is_depth || is_stencil {
                    true => Vec::new(),
                    false => alloc::vec![Some(target)],
                },
                depth: is_depth.then_some(target),
                stencil: is_stencil.then_some(target),
                shading_rate: None,
            })));
        self.commands.push(Command::SetRenderPipeline(pipeline));
        if let Some(entry) = own.entry {
            self.commands
                .push(set_table(builtin::TABLE, entry, BindPoint::Drawing));
        }
        self.commands.push(Command::SetViewports {
            first: 0,
            viewports: alloc::vec![Viewport {
                x: 0.0,
                y: 0.0,
                width: width as f32,
                height: height as f32,
                near: 0.0,
                far: 1.0,
            }],
        });
        self.commands.push(Command::SetScissors {
            first: 0,
            scissors: alloc::vec![area],
        });
        let on_screen = |along: i32, size: u32| along as f32 / size as f32 * 2.0 - 1.0;
        let mut constants: Vec<u32> = [
            on_screen(first[0], width),
            on_screen(first[1], height),
            on_screen(second[0], width),
            on_screen(second[1], height),
        ]
        .into_iter()
        .chain(own.from)
        .map(f32::to_bits)
        .collect();
        debug_assert_eq!(constants.len() * 4, CONSTANT_BYTES);
        constants.resize(builtin::ROWS_AFTER_RECTANGLE as usize, 0);
        constants.extend(own.more);
        self.commands.push(Command::PushConstants {
            point: BindPoint::Drawing,
            offset: 0,
            bytes: words(&constants),
        });
        self.commands.push(Command::Draw(Draw::Vertices {
            vertices: 4,
            instances: 1,
            first_vertex: 0,
            first_instance: 0,
        }));
        self.commands.push(Command::EndRendering);
        Ok(())
    }

    fn to_image(
        &mut self,
        from: TexelRows,
        to: &ImagePart,
        size: [u32; 3],
    ) -> Result<(), GpuError> {
        let view = plain_view(to)?;
        let packing = packing_of(to.image.description.format, to.aspect)
            .ok_or(GpuError::Unsupported("a copy of this format"))?;
        let [x, y, z] = in_blocks(&to.image, to.origin);
        let [width, height, depth] = in_blocks(&to.image, size);
        let key = BlitKey {
            source: BlitSource::Memory(packing),
            written: written_of(to.aspect),
            format: view.format,
            samples: 1,
        };
        for layer in 0..depth.max(to.layers) {
            let mut more = alloc::vec![0; rows::WORDS];
            let mut set = |place: u32, word: u32| more[place as usize] = word;
            set(rows::ADDRESS, from.address as u32);
            set(rows::ADDRESS + 1, (from.address >> 32) as u32);
            set(rows::ROW_BYTES, from.row_bytes);
            set(rows::IMAGE_BYTES, from.image_bytes as u32);
            set(rows::IMAGE_BYTES + 1, (from.image_bytes >> 32) as u32);
            set(rows::ORIGIN, x);
            set(rows::ORIGIN + 1, y);
            set(rows::ORIGIN + 2, layer);
            self.draw_rectangle(Rectangles {
                key,
                target: layer_target(view, z + layer),
                to: [
                    [x as i32, y as i32],
                    [(x + width) as i32, (y + height) as i32],
                ],
                from: [0.0; 5],
                more,
                entry: None,
                keeps: true,
            })?;
        }
        self.restore_drawing();
        Ok(())
    }

    fn from_image(
        &mut self,
        from: &ImagePart,
        to: TexelRows,
        size: [u32; 3],
    ) -> Result<(), GpuError> {
        let view = plain_view(from)?;
        let packing = packing_of(from.image.description.format, from.aspect)
            .ok_or(GpuError::Unsupported("a copy of this format"))?;
        let fetching = Fetching {
            written: written_of(from.aspect),
            taken: Taken::Fetched,
            dimensions: dimensions(view.shape),
            is_arrayed: view.is_arrayed,
            is_multisampled: false,
            sampler_at: 0,
        };
        let steps = self
            .device()
            .own_steps(StepsKey::ToMemory(packing, fetching))?;
        let entry = self.entry(&view, &Sampler::default())?;
        let [x, y, z] = in_blocks(&from.image, from.origin);
        let [width, height, depth] = in_blocks(&from.image, size);
        let depth = depth.max(from.layers);
        let mut own = [0u32; rows::WORDS];
        let mut set = |place: u32, values: &[u32]| {
            own[place as usize..place as usize + values.len()].copy_from_slice(values);
        };
        let halves = |wide: u64| [wide as u32, (wide >> 32) as u32];
        set(rows::ADDRESS, &halves(to.address));
        set(rows::ROW_BYTES, &[to.row_bytes]);
        set(rows::IMAGE_BYTES, &halves(to.image_bytes));
        set(rows::ORIGIN, &[x, y, z]);
        set(rows::SIZE, &[width, height, depth]);
        let step = &steps[0];
        let [across, down, _] = step.workgroup;
        self.commands
            .push(Command::SetComputePipeline(alloc::sync::Arc::clone(step)));
        self.commands
            .push(set_table(builtin::TABLE, entry, BindPoint::Compute));
        self.commands.push(Command::PushConstants {
            point: BindPoint::Compute,
            offset: 0,
            bytes: words(&own),
        });
        self.commands.push(Command::Dispatch {
            groups: [width.div_ceil(across), height.div_ceil(down), depth],
        });
        self.restore_compute();
        Ok(())
    }

    fn between_images(
        &mut self,
        from: &ImagePart,
        to: &ImagePart,
        size: [u32; 3],
    ) -> Result<(), GpuError> {
        let source = plain_view(from)?;
        let target = plain_view(to)?;
        let samples = to.image.description.samples.max(1);
        let is_multisampled = samples > 1;
        let fetching = Fetching {
            written: written_of(to.aspect),
            taken: if is_multisampled {
                Taken::EachSample
            } else {
                Taken::Fetched
            },
            dimensions: dimensions(source.shape),
            is_arrayed: source.is_arrayed,
            is_multisampled,
            sampler_at: self.sampler_at(),
        };
        let entry = self.entry(&source, &Sampler::default())?;
        let [from_x, from_y, from_z] = in_blocks(&from.image, from.origin);
        let [x, y, z] = in_blocks(&to.image, to.origin);
        let [width, height, depth] = in_blocks(&from.image, size);
        for layer in 0..depth.max(from.layers).max(to.layers) {
            self.draw_rectangle(Rectangles {
                key: BlitKey {
                    source: BlitSource::Image(fetching),
                    written: fetching.written,
                    format: target.format,
                    samples,
                },
                target: layer_target(target, z + layer),
                to: [
                    [x as i32, y as i32],
                    [(x + width) as i32, (y + height) as i32],
                ],
                from: [
                    from_x as f32,
                    from_y as f32,
                    (from_x + width) as f32,
                    (from_y + height) as f32,
                    (from_z + layer) as f32,
                ],
                more: Vec::new(),
                entry: Some(entry),
                keeps: true,
            })?;
        }
        self.restore_drawing();
        Ok(())
    }

    /// Copies between views, larger or smaller, in another format, or turned round.
    pub fn blit(&mut self, blit: &Blit) {
        self.attempt(|recorder| recorder.write_blit(blit));
    }

    fn write_blit(&mut self, blit: &Blit) -> Result<(), GpuError> {
        let [from, to] = [&blit.from, &blit.to];
        let written = numbers_written(to.format, to.aspect);
        let fetching = Fetching {
            written,
            taken: Taken::Sampled,
            dimensions: dimensions(from.shape),
            is_arrayed: from.is_arrayed,
            is_multisampled: false,
            sampler_at: self.sampler_at(),
        };
        let filter = match written {
            Written::Float => blit.filter,
            _ => Filter::Nearest,
        };
        let sampler = Sampler {
            larger: filter,
            smaller: filter,
            beyond: [Beyond::Side; 3],
            ..Sampler::default()
        };
        let entry = self.entry(from, &sampler)?;
        let size = from.size();
        let [from_first, from_second] = blit.from_corners;
        let [to_first, to_second] = blit.to_corners;
        let part = |corner: [i32; 3], axis: usize| corner[axis] as f32 / size[axis] as f32;
        let is_deep = from.shape == ViewShape::Three;
        let slices = to_first[2].abs_diff(to_second[2]).max(1);
        let layers = if is_deep || to.shape == ViewShape::Three {
            slices
        } else {
            to.layers
        };
        for layer in 0..layers {
            let along = (layer as f32 + 0.5) / layers as f32;
            let along = if to_first[2] > to_second[2] {
                1.0 - along
            } else {
                along
            };
            let deep = match is_deep {
                true => {
                    let [near, far] = [from_first, from_second].map(|corner| part(corner, 2));
                    near + (far - near) * along
                }
                false => layer as f32,
            };
            let first_slice = match to.shape {
                ViewShape::Three => to_first[2].min(to_second[2]).max(0) as u32,
                _ => 0,
            };
            self.draw_rectangle(Rectangles {
                key: BlitKey {
                    source: BlitSource::Image(fetching),
                    written,
                    format: to.format,
                    samples: to.image.description.samples.max(1),
                },
                target: layer_target(*to, first_slice + layer),
                to: [[to_first[0], to_first[1]], [to_second[0], to_second[1]]],
                from: [
                    part(from_first, 0),
                    part(from_first, 1),
                    part(from_second, 0),
                    part(from_second, 1),
                    deep,
                ],
                more: Vec::new(),
                entry: Some(entry),
                keeps: true,
            })?;
        }
        self.restore_drawing();
        Ok(())
    }

    /// Makes one texel of the samples of each, in a rectangle of `size` texels.
    pub fn resolve(
        &mut self,
        from: (&ImageView, [u32; 2]),
        to: (&ImageView, [u32; 2]),
        size: [u32; 2],
        resolve: Resolve,
    ) {
        self.attempt(|recorder| recorder.write_resolve(from, to, size, resolve));
    }

    pub(crate) fn write_resolve(
        &mut self,
        (from, [from_x, from_y]): (&ImageView, [u32; 2]),
        (to, [x, y]): (&ImageView, [u32; 2]),
        [width, height]: [u32; 2],
        resolve: Resolve,
    ) -> Result<(), GpuError> {
        let samples = from.image.description.samples.max(1);
        let written = numbers_written(to.format, to.aspect);
        let taken = match (resolve, written) {
            (Resolve::Average, Written::Float | Written::Depth) => Taken::Average(samples),
            (Resolve::Average | Resolve::First, _) => Taken::Fetched,
            (Resolve::Least, _) => Taken::Least(samples),
            (Resolve::Most, _) => Taken::Most(samples),
        };
        let fetching = Fetching {
            written,
            taken,
            dimensions: 2,
            is_arrayed: from.is_arrayed,
            is_multisampled: samples > 1,
            sampler_at: self.sampler_at(),
        };
        let entry = self.entry(from, &Sampler::default())?;
        for layer in 0..to.layers.max(1) {
            self.draw_rectangle(Rectangles {
                key: BlitKey {
                    source: BlitSource::Image(fetching),
                    written,
                    format: to.format,
                    samples: 1,
                },
                target: layer_target(*to, layer),
                to: [
                    [x as i32, y as i32],
                    [(x + width) as i32, (y + height) as i32],
                ],
                from: [
                    from_x as f32,
                    from_y as f32,
                    (from_x + width) as f32,
                    (from_y + height) as f32,
                    layer as f32,
                ],
                more: Vec::new(),
                entry: Some(entry),
                keeps: true,
            })?;
        }
        self.restore_drawing();
        Ok(())
    }

    /// Fills a view with one colour, or a depth or a stencil.
    pub fn clear_view(&mut self, view: &ImageView, colour: [u32; 4]) {
        for level in 0..view.levels {
            let own = ImageView {
                first_level: view.first_level + level,
                levels: 1,
                ..*view
            };
            let layers = match view.shape {
                ViewShape::Three => own.size()[2],
                _ => view.layers,
            };
            let [width, height, _] = own.size();
            for layer in 0..layers {
                let target = Some(Target {
                    view: layer_target(own, layer),
                    load: LoadTarget::Clear(match view.aspect {
                        Aspect::Stencil => [0, colour[0], 0, 0],
                        _ => colour,
                    }),
                    is_kept: true,
                    resolve: None,
                });
                let is = |aspect: Aspect| target.filter(|_| view.aspect == aspect);
                self.commands
                    .push(Command::BeginRendering(Box::new(Rendering {
                        area: Rectangle {
                            x: 0,
                            y: 0,
                            width,
                            height,
                        },
                        layers: 1,
                        view_mask: 0,
                        colours: is(Aspect::Colour).map(Some).into_iter().collect(),
                        depth: is(Aspect::Depth),
                        stencil: is(Aspect::Stencil),
                        shading_rate: None,
                    })));
                self.commands.push(Command::EndRendering);
            }
        }
    }

    /// Makes each smaller level of an image from the one before.
    pub fn make_levels(&mut self, view: &ImageView) {
        for level in 1..view.levels {
            let at = |level: u32| ImageView {
                first_level: view.first_level + level,
                levels: 1,
                ..*view
            };
            let [from, to] = [at(level - 1), at(level)];
            let corners = |view: &ImageView| {
                let [width, height, depth] = view.size();
                let depth = if view.shape == ViewShape::Three {
                    depth
                } else {
                    1
                };
                [[0; 3], [width as i32, height as i32, depth as i32]]
            };
            self.push(Command::Barrier(Barrier::full()));
            self.blit(&Blit {
                from,
                to,
                from_corners: corners(&from),
                to_corners: corners(&to),
                filter: Filter::Linear,
            });
        }
    }
}
