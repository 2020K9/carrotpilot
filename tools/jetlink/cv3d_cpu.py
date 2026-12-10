"""Review-only CPU composition on the original RGBA output path."""
from contextlib import contextmanager
import time
import numpy as np
from PIL import Image, ImageOps

W, H = 1920, 480
X0, X1 = 392, 1552
MAX_PIXELS = 4096 * 2160
MAX_AGE = 0.5

class CpuComposite:
    def __init__(self, stream, *, portrait_turn=None, clock=time.monotonic):
        if portrait_turn not in (None, -1, 1):
            raise ValueError("portrait_turn must be calibrated")
        self.stream = stream
        self.portrait_turn = portrait_turn
        self.clock = clock
        self.cached_frame = None
        self.cached_rgb = None
        self.last_log = float('-inf')

    def _tile(self, frame):
        w, h = frame.width, frame.height
        if type(w) is not int or type(h) is not int or not (0 < w <= 4096 and 0 < h <= 4096 and w*h <= MAX_PIXELS):
            raise ValueError("invalid frame dimensions")
        if not isinstance(frame.rgb, bytes) or len(frame.rgb) != w*h*3:
            raise ValueError("invalid RGB24 frame")
        if self.cached_frame is not frame:
            image = Image.frombytes('RGB', (w, h), frame.rgb)
            tile = ImageOps.fit(image, (X1-X0, H), Image.Resampling.BILINEAR)
            self.cached_rgb = np.asarray(tile)
            self.cached_frame = frame
        return self.cached_rgb

    def apply(self, base, width, height, *, portrait=False):
        if (width, height) != ((H, W) if portrait else (W, H)):
            return base
        if portrait and self.portrait_turn is None:
            return base
        frame = self.stream.latest(max_age=MAX_AGE)
        if frame is None:
            return base
        age = self.clock() - frame.received_at
        if not 0 <= age <= MAX_AGE:
            return base
        tile = self._tile(frame)
        # Never modify the original native readback allocation; retain ownership
        # for the original encoder and return an independent CPU buffer.
        view = memoryview(base).cast('B')
        if view.nbytes != width*height*4:
            raise ValueError("invalid RGBA output size")
        result = bytearray(view)
        pixels = np.frombuffer(result, dtype=np.uint8).reshape(height, width, 4)
        landscape = np.rot90(pixels, -self.portrait_turn) if portrait else pixels
        landscape[:, X0:X1, :3] = tile
        landscape[:, X0:X1, 3] = 255
        return result

    def guarded(self, base, width, height, *, portrait=False):
        try:
            return self.apply(base, width, height, portrait=portrait)
        except Exception as exc:
            now = self.clock()
            if now - self.last_log >= 5:
                self.last_log = now
                try:
                    self.stream.log(f"cv3d CPU overlay fallback: {type(exc).__name__}: {exc}")
                except Exception:
                    pass
            return base


def attach_cpu(renderer_cls, stream, *, allow_overlay, portrait_turn=None):
    """Caller must validate state, central ROI safety and portrait orientation.

    No decoder, network thread or GPU texture is created here. This hook must
    replace, not coexist with, the previous cv3d GPU road-rendering hook.
    """
    if not callable(allow_overlay):
        raise TypeError("explicit overlay eligibility predicate required")
    if getattr(renderer_cls, '_cv3d_attached', False):
        raise RuntimeError("existing GPU hook must be removed first")
    if getattr(renderer_cls, '_cv3d_cpu_attached', False):
        raise RuntimeError("CPU hook already attached")
    original = renderer_cls.render_to_rgba_buffer
    composer = CpuComposite(stream, portrait_turn=portrait_turn)

    @contextmanager
    def wrapped(self, state, portrait_upload=False, output_width=None, output_height=None):
        with original(self, state, portrait_upload=portrait_upload,
                      output_width=output_width, output_height=output_height) as (base, w, h):
            # Errors from the original renderer or encoder are not suppressed.
            try:
                permitted = allow_overlay(state) is True
            except Exception:
                permitted = False
            result = composer.guarded(base, w, h, portrait=portrait_upload) if permitted else base
            yield result, w, h

    renderer_cls.render_to_rgba_buffer = wrapped
    renderer_cls._cv3d_cpu_attached = True
    return composer
