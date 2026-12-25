//! Texels out of compressed blocks, for the software device and for GPUs whose own hardware
//! doesn't know a format.

mod astc;
mod bptc;
mod etc;
mod s3tc;

use crate::format::BlockCoding;
use crate::texel::Texel;

/// The bits of a block, taken from the lowest on.
struct Bits {
    left: u128,
}

impl Bits {
    fn of(bytes: &[u8]) -> Self {
        let mut whole = [0; 16];
        whole.copy_from_slice(&bytes[..16]);
        Self {
            left: u128::from_le_bytes(whole),
        }
    }

    fn take(&mut self, count: u32) -> u32 {
        let taken = self.left & ((1 << count) - 1);
        self.left >>= count;
        taken as u32
    }
}

const ONE: u32 = 0x3F80_0000;

/// A colour of eight bits a channel as floats.
fn as_floats(colour: [u8; 4]) -> Texel {
    colour.map(|channel| (f32::from(channel) / 255.0).to_bits())
}

/// Decodes the block in `bytes`, whose size is `size`, into its texels.
pub(crate) fn decode(coding: BlockCoding, size: [u32; 2], bytes: &[u8], texels: &mut [Texel]) {
    match coding {
        BlockCoding::Bc1 { has_alpha } => s3tc::colours(bytes, Some(has_alpha), texels),
        BlockCoding::Bc2 => {
            s3tc::colours(&bytes[8..], None, texels);
            s3tc::even_alphas(bytes, texels);
        }
        BlockCoding::Bc3 => {
            s3tc::colours(&bytes[8..], None, texels);
            s3tc::channel(bytes, false, texels, 3);
        }
        BlockCoding::Bc4 { is_signed } => {
            texels.fill([0, 0, 0, ONE]);
            s3tc::channel(bytes, is_signed, texels, 0);
        }
        BlockCoding::Bc5 { is_signed } => {
            texels.fill([0, 0, 0, ONE]);
            s3tc::channel(bytes, is_signed, texels, 0);
            s3tc::channel(&bytes[8..], is_signed, texels, 1);
        }
        BlockCoding::Bc6 { is_signed } => bptc::floats(bytes, is_signed, texels),
        BlockCoding::Bc7 => bptc::colours(bytes, texels),
        BlockCoding::Etc2 => etc::colours(bytes, false, texels),
        BlockCoding::Etc2Punched => etc::colours(bytes, true, texels),
        BlockCoding::Etc2Alpha => {
            etc::colours(&bytes[8..], false, texels);
            etc::alphas(bytes, texels);
        }
        BlockCoding::EacRed { is_signed } => {
            texels.fill([0, 0, 0, ONE]);
            etc::channel(bytes, is_signed, texels, 0);
        }
        BlockCoding::EacRedGreen { is_signed } => {
            texels.fill([0, 0, 0, ONE]);
            etc::channel(bytes, is_signed, texels, 0);
            etc::channel(&bytes[8..], is_signed, texels, 1);
        }
        BlockCoding::Astc { is_high } => astc::decode(bytes, size, is_high, texels),
    }
}
