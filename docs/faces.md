# Faces: annotate once, carry to other angles

A **face** is one face of a rock with its climbs: a **key photo**, taken as square to the face as you can and drawn by hand, and **angles**, other photos of the same face. You draw lines only on the key photo. The server carries them onto every angle, and you check them there instead of drawing each angle again. Carried lines are the same shape on every photo, which lines drawn again by hand never are.

A face is not a formation. A formation (an OpenBeta area such as Pedestal Buttress) can have several faces, each with its own key photo, and one face's photo can take climbs from neighbouring formations as any photo can.

## What happens when

| Event | What the server does |
| --- | --- |
| A photo is added as an angle | Carries every key line onto it |
| The key photo is saved on the desk | Carries the climbs that changed onto every angle, including angles that didn't have them yet; climbs taken off the key come off the angles |
| A line spread from another photo moves the key | The angles follow the key |
| The key photo is swapped | Carries all of the new key's lines; the old key becomes an angle |
| **Carry again** (`POST /desk/api/faces/{id}/recarry`) | Carries every key line again |

A carried line arrives as a guess: dotted on the desk, with **Looks right** to check it (`kind` `guess`, `from_photo` the key, `method` `carried`). A checked one is `confirmed`. The next carry may replace both.

Any other line on an angle is **pinned**: drawn or fixed by hand there, it stays when the key changes, and it is never spread to other photos. To let the key's lines replace hand-drawn ones (a photo drawn before faces existed), add the angle or carry again with `replace_drawn: true`.

Lines spread between photos that aren't angles work as before (newest line wins), except that they never land on an angle: an angle always takes its lines from its key.

Where the matcher can't place a line (a different face, too steep an angle, the climb outside the photo), the angle lists the climb under `to_draw`, for drawing by hand or carrying by spots.

A photo can be an angle of more than one face, and take lines from each key. It can be the key of only one face. Held-out test photos (the gold set) never join a face.

## In the field

On the capture page (Add reference photos), **Next photo is the key** makes the next photo a face's key photo, with an optional face name. Every photo after it goes up as an angle of that face until **Done with this face**. The face lasts a page reload. A key photo is never a Test shot: arming a face on Test switches to Base, and a Test photo taken while a face is on stays out of it.

Each angle is checked against the key on the phone as soon as it's taken, from both photos' features, with the same matcher the desk carries with (`face_check` in the browser module, `matcher::face_check` in Rust):

| Verdict | Means |
| --- | --- |
| Lines will carry | The angle matches the key and shows nearly all of its view |
| Partly | It matches, but part of the key's view is outside it: climbs there need drawing by hand |
| Almost the key's view | It matches, but from about the same spot: step aside for a new angle |
| Won't carry | It doesn't match the key (another face, or too far round): it still goes up, and its climbs get drawn by hand |

Where it matches, the key's outline and its start taps are drawn on the angle, so you can see which climbs it covers. The check needs the key's features from this visit and the extraction module; without them the angle still goes up and the desk shows whether lines carried.

The upload names the face with two form fields on `POST /web/captures`: `face_key`, the key photo's id (its own id for the key), and `face_name`, sent with the key. The server makes the face `face-<key>` if it isn't there yet (an angle can arrive before its key), adds each angle and carries onto it, and answers with the face's id in `face`. An angle skips the usual line pre-fill, as its lines come from the key.

## Desk API

All under `/desk/api`, for crag admins and super admins, within their crags (by the key photo's area; angles outside their crags are left out).

| Request | Does |
| --- | --- |
| `GET /faces` | Every face: `id`, `name`, `key_photo`, `key_climbs` (`climb_uuid`, `climb_name`), and per angle `carried`, `checked`, `pinned`, `to_draw` (climb ids) |
| `POST /faces` `{"key_photo", "name"?}` | Makes a face. Its id is `face-<key photo>`, so a retry is the same face |
| `PUT /faces/{id}` `{"name"?, "key_photo"?}` | Renames it, or swaps its key photo |
| `DELETE /faces/{id}` | Deletes the face, not its photos or lines |
| `POST /faces/{id}/angles` `{"photo", "replace_drawn"?}` | Adds an angle and carries the key's lines onto it |
| `DELETE /faces/{id}/angles/{photo}` | Takes the photo out of the face; its lines stay |
| `POST /faces/{id}/recarry` `{"replace_drawn"?}` | Carries the key's lines onto every angle again |

Faces are stored in `faces` and `face_angles` in `climbid.db`, added without a schema version bump: the server creates them the first time it opens a database without them.

## How well it carries

`climbid-matcher eval-lines --hand-only` measures it on real photos, by how far the camera swung between the two photos ([command-line.md](command-line.md)).
