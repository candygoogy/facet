# Offline text recognition

Install `text-find.onnx` and `text-read.onnx` beside `facet.exe`. Facet loads
only the exact files listed below. Both models and the reader alphabet are
from PaddlePaddle and distributed under the [Apache License 2.0](LICENSE-APACHE).

| File | Bytes | SHA-256 |
| --- | ---: | --- |
| `text-find.onnx` | 935868 | `1c0bd6ff3d9097ce91df309fa0b789198019cd99aeaaa784cacd1be836766187` |
| `text-read.onnx` | 10636321 | `d6e8814f0fad88025bf666a778b5c282b41f1b7592e6a1629604a15c56585293` |
| [Alphabet](../src/model/alphabet.txt) | 56239 | `42e8a0edc6ce53421aee16ff2c668b42d38a9e32a2b0056ffdcfaaeaf06f1b46` |

## Original files

* [PP-OCRv6 tiny detector](https://huggingface.co/PaddlePaddle/PP-OCRv6_tiny_det_onnx/tree/2ba1506c0380b8f0b03dd142459aac66d4421f6c)
  * `inference.onnx` SHA-256 `193bab7a04fca699a6c82e6abb5b81bdb28177f0abd4062552b04908dafb19f8`
* [PP-OCRv6 small recognizer](https://huggingface.co/PaddlePaddle/PP-OCRv6_small_rec_onnx/tree/b8f84f0b80c529de40b4fbb3544b84fa7233a513)
  * `inference.onnx` SHA-256 `5435fd747c9e0efe15a96d0b378d5bd157e9492ed8fd80edf08f30d02fa24634`
  * `inference.yml` SHA-256 `ab078671bb49f06228eadccd34f1bb501e157f7a047095ffb943ba81512c77d1`

## Modifications for Facet

Both graphs store their large weights in half precision. In graph order,
convert each float32 initializer with more than 64 elements to float16,
append `_h` to its name and prepend a Cast node named `w_` plus the original
name. The Cast outputs float32 under the original initializer name. Keep
the remaining graph unchanged. The converted files were serialized with
ONNX 1.24.

The alphabet is the reader's `character_dict` from `inference.yml` in order,
concatenated as UTF-8 without separators or a trailing newline. The decoder
adds the initial CTC blank and the final space.
