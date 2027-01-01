//! Window lifetime and memory use after closing pins.

use std::time::Instant;

use snip_geometry::{Bitmap, Point, Size};
use snip_render::{Backend, Renderer};

use super::{PinManager, PinOptions};
