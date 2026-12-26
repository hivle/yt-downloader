"""Fills the app with a nice looking list for the README's pictures: a few of
Blender's open movies, as if they had been downloaded. Give it the app's data
folder. (The link to copy, for the preview, is printed.)"""
import json, os, sys, urllib.request

data = sys.argv[1]
MOVIES = [
    ("WhWc3b3KhnY", "Spring - Blender Open Movie", "1080p · 148 MB"),
    ("SkVqJ1SGeL0", "Caminandes 3: Llamigos", "MP3 320 kbps · 6 MB"),
]
thumbs = os.path.join(data, "thumbs")
os.makedirs(thumbs, exist_ok=True)
rows = []
for i, (video, title, status) in enumerate(MOVIES):
    thumb = os.path.join(thumbs, f"demo-{i}.jpg")
    urllib.request.urlretrieve(f"https://i.ytimg.com/vi/{video}/mqdefault.jpg", thumb)
    # (a row's buttons are there only while its file is)
    movie = os.path.join(data, f"demo-{i}.mp4")
    open(movie, "w").close()
    rows.append(dict(title=title, status=status, failed=False, files=[movie], thumb=thumb, detail=""))
with open(os.path.join(data, "history.json"), "w", encoding="utf-8") as f:
    json.dump(rows, f)
# A window just as high as this needs.
with open(os.path.join(data, "settings.json"), "w") as f:
    json.dump(dict(win_w=440, win_h=460, win_x=40, win_y=40), f)
print("https://www.youtube.com/watch?v=jNQXAC9IVRw", end="")
