# Generated image previews

Generated images start as compact previews in the chat. To change their maximum
height, add this to `~/.jcode/config.toml` (or `$JCODE_HOME/config.toml`):

```toml
[display]
generated_image_preview_rows = 10
```

The default is 6 terminal rows. Integer values are clamped to 3 through 32.
The actual height can be smaller to preserve the image's aspect ratio and fit
the available width. This affects the initial preview, not other inline images
or the expanded image sizes. Restart Jcode to apply a configuration change.
