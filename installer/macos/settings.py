# The dmg window's layout (NOM-398, the owner's v6-a of 2026-12-12), read by dmgbuild through layout.sh:
#   dmgbuild -s settings.py -D app=<empty Nomo.app folder> -D background=<background.png> Nomo <layout.dmg>
# check-layout.py asserts these same values in the .DS_Store, and background.html draws the picture for them.
APP = "Nomo.app"

# HFS+, the filesystem every supported macOS (12 and later) opens. dmgbuild shrinks the image to its content;
# the sign job grows it again for the signed app (tools/sign-macos.sh app).
format = "ULFO"
filesystem = "HFS+"
# A stand-in: an EMPTY folder named Nomo.app. The sign job swaps the signed app in, so no app byte ever passes
# through this tool, and no stale copy is left in the image's free blocks.
files = [defines["app"]]
symlinks = {"Applications": "/Applications"}
# background.png and background@2x.png: dmgbuild joins the two into one HiDPI .background.tiff (tiffutil).
background = defines["background"]

# 600 x 400 pt of content (the picture's size) under Finder's 28 pt title bar; no toolbar, sidebar, path bar,
# status bar or tab bar.
window_rect = ((200, 120), (600, 428))
show_status_bar = False
show_tab_view = False
show_toolbar = False
show_pathbar = False
show_sidebar = False
default_view = "icon-view"
arrange_by = None
icon_size = 128
text_size = 13
label_pos = "bottom"
show_icon_preview = False
show_item_info = False
include_list_view_settings = False
icon_locations = {APP: (160, 196), "Applications": (440, 196)}
