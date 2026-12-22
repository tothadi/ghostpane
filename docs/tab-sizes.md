# Tab sizes

The `size` parameter of `open` and `compare_open`, and the `resize` tool. Test in `bench/local/viewport.py`.

## How tab sizes work

Tab sizes (`size` on `open` and `compare_open`, `resize`; `Runtime::resize`): only the viewport changes
(`set_viewport`, `was_resized`), never device emulation (user agent, touch, `mobile`), which pages could see and
which wouldn't match the fingerprint. A size the agent chose sets `Tab::fixed_size`: the window then doesn't fit the
viewport to itself (`WindowHost::fit`, `fixed_layout`) and shows the page in a slot under its size like a pair's
pages (`View::slots(sizes, fixed)`, the user's mouse mapped through the slot's scale). `fit` compares the tab's
viewport with the page area instead of remembering what it fitted last, so a tab that goes back to the default
size fits again. `resize` waits until the page reports the size and a frame of that size is painted (`Status`'s
`frame_size`). Sizes are checked in core (`check_size`: 200×200 to 3840×2160; frames grow with the size). The
replay's video export letterboxes frames of different sizes.
