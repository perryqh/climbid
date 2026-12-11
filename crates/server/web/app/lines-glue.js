let climbidLinesWasm = (function(exports) {
    let script_src;
    if (typeof document !== 'undefined' && document.currentScript !== null) {
        script_src = new URL(document.currentScript.src, location.href).toString();
    }

    /**
     * Carry by picks (`climbid_engine_lines::carry::by_picks`, issue 184), so the
     * desk can show where lines will land while the spots are tapped:
     * `new CarryPicks(fromW, fromH, toW, toH)`, `line(points, hidden)` for each
     * line on the source photo, then `run(picks)` as often as the spots change.
     */
    class CarryPicks {
        __destroy_into_raw() {
            const ptr = this.__wbg_ptr;
            this.__wbg_ptr = 0;
            CarryPicksFinalization.unregister(this);
            return ptr;
        }
        free() {
            const ptr = this.__destroy_into_raw();
            wasm.__wbg_carrypicks_free(ptr, 0);
        }
        /**
         * The next line on the source photo: `[x0, y0, ...]` in photo fractions and
         * its hidden point ranges `[a0, b0, ...]`.
         * @param {Float64Array | number[]} points
         * @param {Uint32Array | number[]} hidden
         */
        line(points, hidden) {
            let ptr0, len0, ptr1, len1;
            try {
                ptr0 = passArrayF64ToWasm0(points, wasm.__wbindgen_malloc);
                len0 = WASM_VECTOR_LEN;
                ptr1 = passArray32ToWasm0(hidden, wasm.__wbindgen_malloc);
                len1 = WASM_VECTOR_LEN;
            } catch (e) {
                if (ptr1) { wasm.__wbindgen_free(ptr1, len1 * 4, 4); }
                if (ptr0) { wasm.__wbindgen_free(ptr0, len0 * 8, 8); }
                throw e;
            }
            wasm.carrypicks_line(this.__wbg_ptr, ptr0, len0, ptr1, len1);
        }
        /**
         * Between a `from_w` x `from_h` photo and a `to_w` x `to_h` one (upright pixels).
         * @param {number} from_w
         * @param {number} from_h
         * @param {number} to_w
         * @param {number} to_h
         */
        constructor(from_w, from_h, to_w, to_h) {
            const ret = wasm.carrypicks_new(from_w, from_h, to_w, to_h);
            this.__wbg_ptr = ret;
            CarryPicksFinalization.register(this, this.__wbg_ptr, this);
            return this;
        }
        /**
         * The lines carried by `picks` (`[fromX, fromY, toX, toY, ...]`, photo
         * fractions): `{"lines": [{"points", "hidden"} or null per line]}`, null
         * where a line lands off the target; or `{"refused": why}` in words, as the
         * server says it.
         * @param {Float64Array | number[]} picks
         * @returns {string}
         */
        run(picks) {
            let deferred2_0;
            let deferred2_1;
            try {
                const ptr0 = passArrayF64ToWasm0(picks, wasm.__wbindgen_malloc);
                const len0 = WASM_VECTOR_LEN;
                const ret = wasm.carrypicks_run(this.__wbg_ptr, ptr0, len0);
                deferred2_0 = ret[0];
                deferred2_1 = ret[1];
                return getStringFromWasm0(ret[0], ret[1]);
            } finally {
                wasm.__wbindgen_free(deferred2_0, deferred2_1, 1);
            }
        }
    }
    if (Symbol.dispose) CarryPicks.prototype[Symbol.dispose] = CarryPicks.prototype.free;
    exports.CarryPicks = CarryPicks;

    /**
     * The climb catalogue (`climbid_engine_topo::pack`, issue 181), built from the
     * listing `/desk/api/climbs/all` sends: the same searches and lists the server
     * gives, for a phone with no signal. Answers are JSON.
     */
    class Catalog {
        __destroy_into_raw() {
            const ptr = this.__wbg_ptr;
            this.__wbg_ptr = 0;
            CatalogFinalization.unregister(this);
            return ptr;
        }
        free() {
            const ptr = this.__destroy_into_raw();
            wasm.__wbg_catalog_free(ptr, 0);
        }
        /**
         * How many climbs it holds.
         * @returns {number}
         */
        climbs() {
            const ret = wasm.catalog_climbs(this.__wbg_ptr);
            return ret >>> 0;
        }
        /**
         * The climbs of one area itself, left to right: `[ClimbRow]`.
         * @param {string} area
         * @returns {string}
         */
        climbs_in(area) {
            let deferred2_0;
            let deferred2_1;
            try {
                const ptr0 = passStringToWasm0(area, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
                const len0 = WASM_VECTOR_LEN;
                const ret = wasm.catalog_climbs_in(this.__wbg_ptr, ptr0, len0);
                deferred2_0 = ret[0];
                deferred2_1 = ret[1];
                return getStringFromWasm0(ret[0], ret[1]);
            } finally {
                wasm.__wbindgen_free(deferred2_0, deferred2_1, 1);
            }
        }
        /**
         * The climbs to offer for a photo (the suggest page's `api/near`): `area`
         * may be empty, `lat`/`lng` NaN when unknown, `on` the climbs already on
         * the photo, comma separated.
         * @param {string} area
         * @param {number} lat
         * @param {number} lng
         * @param {string} on
         * @returns {string}
         */
        near(area, lat, lng, on) {
            let deferred5_0;
            let deferred5_1;
            try {
                const val3 = +lat;
                const val4 = +lng;
                let ptr0, len0, ptr1, len1;
                try {
                    ptr0 = passStringToWasm0(area, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
                    len0 = WASM_VECTOR_LEN;
                    ptr1 = passStringToWasm0(on, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
                    len1 = WASM_VECTOR_LEN;
                } catch (e) {
                    if (ptr1) { wasm.__wbindgen_free(ptr1, len1 * 1, 1); }
                    if (ptr0) { wasm.__wbindgen_free(ptr0, len0 * 1, 1); }
                    throw e;
                }
                const ret = wasm.catalog_near(this.__wbg_ptr, ptr0, len0, val3, val4, ptr1, len1);
                deferred5_0 = ret[0];
                deferred5_1 = ret[1];
                return getStringFromWasm0(ret[0], ret[1]);
            } finally {
                wasm.__wbindgen_free(deferred5_0, deferred5_1, 1);
            }
        }
        /**
         * From the listing's JSON. Throws on JSON that isn't a listing.
         * @param {string} listing
         */
        constructor(listing) {
            const ptr0 = passStringToWasm0(listing, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
            const len0 = WASM_VECTOR_LEN;
            const ret = wasm.catalog_new(ptr0, len0);
            if (ret[2]) {
                throw takeFromExternrefTable0(ret[1]);
            }
            this.__wbg_ptr = ret[0];
            CatalogFinalization.register(this, this.__wbg_ptr, this);
            return this;
        }
        /**
         * Climbs whose name holds `query` (case ignored), by name, at most `limit`:
         * `[ClimbRow]`, as the desk's search answers.
         * @param {string} query
         * @param {number} limit
         * @returns {string}
         */
        search(query, limit) {
            let deferred3_0;
            let deferred3_1;
            try {
                const val2 = +limit;
                const ptr0 = passStringToWasm0(query, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
                const len0 = WASM_VECTOR_LEN;
                const ret = wasm.catalog_search(this.__wbg_ptr, ptr0, len0, val2);
                deferred3_0 = ret[0];
                deferred3_1 = ret[1];
                return getStringFromWasm0(ret[0], ret[1]);
            } finally {
                wasm.__wbindgen_free(deferred3_0, deferred3_1, 1);
            }
        }
        /**
         * Tagged climbs in the order pages list them (known ones left to right,
         * then the rest as tagged). `tags` is JSON `[[uuid, name], ...]`; gives
         * `[ClimbRow]`, or `[]` for JSON that isn't such a list.
         * @param {string} tags
         * @returns {string}
         */
        tagged_order(tags) {
            let deferred2_0;
            let deferred2_1;
            try {
                const ptr0 = passStringToWasm0(tags, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
                const len0 = WASM_VECTOR_LEN;
                const ret = wasm.catalog_tagged_order(this.__wbg_ptr, ptr0, len0);
                deferred2_0 = ret[0];
                deferred2_1 = ret[1];
                return getStringFromWasm0(ret[0], ret[1]);
            } finally {
                wasm.__wbindgen_free(deferred2_0, deferred2_1, 1);
            }
        }
        /**
         * The walls (areas holding climbs) within `reach_m` of the point, nearest
         * first, at most `max`: `[{uuid, name, distance_m}]`.
         * @param {number} lat
         * @param {number} lng
         * @param {number} reach_m
         * @param {number} max
         * @returns {string}
         */
        walls_near(lat, lng, reach_m, max) {
            let deferred1_0;
            let deferred1_1;
            try {
                const ret = wasm.catalog_walls_near(this.__wbg_ptr, lat, lng, reach_m, max);
                deferred1_0 = ret[0];
                deferred1_1 = ret[1];
                return getStringFromWasm0(ret[0], ret[1]);
            } finally {
                wasm.__wbindgen_free(deferred1_0, deferred1_1, 1);
            }
        }
    }
    if (Symbol.dispose) Catalog.prototype[Symbol.dispose] = Catalog.prototype.free;
    exports.Catalog = Catalog;

    /**
     * The desk's save checks (`climbid_engine_topo::validate`, issue 182): the
     * checks the server runs on Save, run on each edit so problems show while
     * drawing. Checked against the pack in the listing `/desk/api/climbs/all`
     * sends, when the server has one; the server's checks against the photo file
     * itself (size, hash) still happen on Save.
     */
    class Checker {
        __destroy_into_raw() {
            const ptr = this.__wbg_ptr;
            this.__wbg_ptr = 0;
            CheckerFinalization.unregister(this);
            return ptr;
        }
        free() {
            const ptr = this.__destroy_into_raw();
            wasm.__wbg_checker_free(ptr, 0);
        }
        /**
         * The issues in a sidecar's JSON, saved as photo `photo_id`:
         * `[{level, at, message}]`, errors first as the server lists them. JSON
         * that isn't a sidecar is one error at `(sidecar)`.
         * @param {string} sidecar
         * @param {string} photo_id
         * @returns {string}
         */
        check(sidecar, photo_id) {
            let deferred3_0;
            let deferred3_1;
            try {
                let ptr0, len0, ptr1, len1;
                try {
                    ptr0 = passStringToWasm0(sidecar, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
                    len0 = WASM_VECTOR_LEN;
                    ptr1 = passStringToWasm0(photo_id, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
                    len1 = WASM_VECTOR_LEN;
                } catch (e) {
                    if (ptr1) { wasm.__wbindgen_free(ptr1, len1 * 1, 1); }
                    if (ptr0) { wasm.__wbindgen_free(ptr0, len0 * 1, 1); }
                    throw e;
                }
                const ret = wasm.checker_check(this.__wbg_ptr, ptr0, len0, ptr1, len1);
                deferred3_0 = ret[0];
                deferred3_1 = ret[1];
                return getStringFromWasm0(ret[0], ret[1]);
            } finally {
                wasm.__wbindgen_free(deferred3_0, deferred3_1, 1);
            }
        }
        /**
         * Whether climbs are checked against a pack.
         * @returns {boolean}
         */
        has_pack() {
            const ret = wasm.checker_has_pack(this.__wbg_ptr);
            return ret !== 0;
        }
        /**
         * From the listing's JSON, or empty for none. A listing with no areas is
         * what a server without a pack sends (climbs tagged in the folder), and the
         * server doesn't check climbs then, so neither does this.
         * @param {string} listing
         */
        constructor(listing) {
            const ptr0 = passStringToWasm0(listing, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
            const len0 = WASM_VECTOR_LEN;
            const ret = wasm.checker_new(ptr0, len0);
            this.__wbg_ptr = ret;
            CheckerFinalization.register(this, this.__wbg_ptr, this);
            return this;
        }
    }
    if (Symbol.dispose) Checker.prototype[Symbol.dispose] = Checker.prototype.free;
    exports.Checker = Checker;

    /**
     * A photo's crack and edge map, for tracing desk segments along the rock
     * (`climbid_engine_lines::trace::EdgeMap`): `new EdgeMap(width, height, rgba)`
     * with a canvas's pixels at working size, then `trace(...)` per segment.
     */
    class EdgeMap {
        __destroy_into_raw() {
            const ptr = this.__wbg_ptr;
            this.__wbg_ptr = 0;
            EdgeMapFinalization.unregister(this);
            return ptr;
        }
        free() {
            const ptr = this.__destroy_into_raw();
            wasm.__wbg_edgemap_free(ptr, 0);
        }
        /**
         * Builds the map of a `width` x `height` image from its RGBA pixels.
         *
         * # Errors
         *
         * When the image is empty or `rgba` doesn't hold `width * height * 4` bytes.
         * @param {number} width
         * @param {number} height
         * @param {Uint8Array | number[]} rgba
         */
        constructor(width, height, rgba) {
            const val2 = +width;
            const val3 = +height;
            const ptr0 = passArray8ToWasm0(rgba, wasm.__wbindgen_malloc);
            const len0 = WASM_VECTOR_LEN;
            const ret = wasm.edgemap_new(val2, val3, ptr0, len0);
            if (ret[2]) {
                throw takeFromExternrefTable0(ret[1]);
            }
            this.__wbg_ptr = ret[0];
            EdgeMapFinalization.register(this, this.__wbg_ptr, this);
            return this;
        }
        /**
         * Traces the segment from `(fx, fy)` to `(tx, ty)`, in photo fractions.
         * Gives `[followed, x0, y0, x1, y1, ...]`: 1 when the segment follows a
         * crack or edge (0 when it stays straight, and the points are just the
         * two ends), then the points, ends exactly as given (after clamping to 0-1).
         * @param {number} fx
         * @param {number} fy
         * @param {number} tx
         * @param {number} ty
         * @returns {Float64Array}
         */
        trace(fx, fy, tx, ty) {
            const ret = wasm.edgemap_trace(this.__wbg_ptr, fx, fy, tx, ty);
            var v1 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
            wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
            return v1;
        }
    }
    if (Symbol.dispose) EdgeMap.prototype[Symbol.dispose] = EdgeMap.prototype.free;
    exports.EdgeMap = EdgeMap;

    /**
     * A photo's rock pieces (`climbid_engine_lines::mask`), added a piece at a
     * time: `new RockPieces(width, height)`, `piece(points, ringLengths)` for each
     * piece in the server's order, then `at(u, v)` for the piece a tap means and
     * `mask(rock)` for the rock mask of the pieces flagged rock.
     */
    class RockPieces {
        __destroy_into_raw() {
            const ptr = this.__wbg_ptr;
            this.__wbg_ptr = 0;
            RockPiecesFinalization.unregister(this);
            return ptr;
        }
        free() {
            const ptr = this.__destroy_into_raw();
            wasm.__wbg_rockpieces_free(ptr, 0);
        }
        /**
         * The index of the piece a tap at `(u, v)` (photo fractions) means: the
         * smallest holding it. -1 when none does.
         * @param {number} u
         * @param {number} v
         * @returns {number}
         */
        at(u, v) {
            const ret = wasm.rockpieces_at(this.__wbg_ptr, u, v);
            return ret;
        }
        /**
         * The rock mask of the pieces whose `rock` flag is 1 (missing flags count
         * as 0): `[kept, x0, y0, x1, y1, ...]`, or empty when nothing chosen is big
         * enough to outline.
         * @param {Uint8Array | number[]} rock
         * @returns {Float64Array}
         */
        mask(rock) {
            const ptr0 = passArray8ToWasm0(rock, wasm.__wbindgen_malloc);
            const len0 = WASM_VECTOR_LEN;
            const ret = wasm.rockpieces_mask(this.__wbg_ptr, ptr0, len0);
            var v2 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
            wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
            return v2;
        }
        /**
         * For the `width` x `height` image the pieces were made on (any scale).
         * @param {number} width
         * @param {number} height
         */
        constructor(width, height) {
            const ret = wasm.rockpieces_new(width, height);
            this.__wbg_ptr = ret;
            RockPiecesFinalization.register(this, this.__wbg_ptr, this);
            return this;
        }
        /**
         * The next piece: its rings' points one after another as `[x0, y0, x1, y1,
         * ...]` in photo fractions, and how many points each ring has. Points past
         * the rings' lengths are ignored.
         * @param {Float64Array | number[]} points
         * @param {Uint32Array | number[]} ring_lengths
         */
        piece(points, ring_lengths) {
            let ptr0, len0, ptr1, len1;
            try {
                ptr0 = passArrayF64ToWasm0(points, wasm.__wbindgen_malloc);
                len0 = WASM_VECTOR_LEN;
                ptr1 = passArray32ToWasm0(ring_lengths, wasm.__wbindgen_malloc);
                len1 = WASM_VECTOR_LEN;
            } catch (e) {
                if (ptr1) { wasm.__wbindgen_free(ptr1, len1 * 4, 4); }
                if (ptr0) { wasm.__wbindgen_free(ptr0, len0 * 8, 8); }
                throw e;
            }
            wasm.rockpieces_piece(this.__wbg_ptr, ptr0, len0, ptr1, len1);
        }
    }
    if (Symbol.dispose) RockPieces.prototype[Symbol.dispose] = RockPieces.prototype.free;
    exports.RockPieces = RockPieces;

    /**
     * The share image's layout (`climbid_engine_lines::share`), built a climb at
     * a time: `new ShareScene(width, height, area)`, `climb(...)` for each climb in
     * the answer's order, then `json()`.
     */
    class ShareScene {
        __destroy_into_raw() {
            const ptr = this.__wbg_ptr;
            this.__wbg_ptr = 0;
            ShareSceneFinalization.unregister(this);
            return ptr;
        }
        free() {
            const ptr = this.__destroy_into_raw();
            wasm.__wbg_sharescene_free(ptr, 0);
        }
        /**
         * The next climb: its legend `label`, its `color`, its line as
         * `[x0, y0, x1, y1, ...]` in photo fractions (empty for none), and whether
         * the line is approximate.
         * @param {string} label
         * @param {string} color
         * @param {Float64Array | number[]} points
         * @param {boolean} dashed
         */
        climb(label, color, points, dashed) {
            const val4 = +dashed;
            let ptr0, len0, ptr1, len1, ptr2, len2;
            try {
                ptr0 = passStringToWasm0(label, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
                len0 = WASM_VECTOR_LEN;
                ptr1 = passStringToWasm0(color, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
                len1 = WASM_VECTOR_LEN;
                ptr2 = passArrayF64ToWasm0(points, wasm.__wbindgen_malloc);
                len2 = WASM_VECTOR_LEN;
            } catch (e) {
                if (ptr2) { wasm.__wbindgen_free(ptr2, len2 * 8, 8); }
                if (ptr1) { wasm.__wbindgen_free(ptr1, len1 * 1, 1); }
                if (ptr0) { wasm.__wbindgen_free(ptr0, len0 * 1, 1); }
                throw e;
            }
            wasm.sharescene_climb(this.__wbg_ptr, ptr0, len0, ptr1, len1, ptr2, len2, val4);
        }
        /**
         * The scene as JSON (`climbid_engine_lines::share::Scene::to_json`).
         * @returns {string}
         */
        json() {
            let deferred1_0;
            let deferred1_1;
            try {
                const ret = wasm.sharescene_json(this.__wbg_ptr);
                deferred1_0 = ret[0];
                deferred1_1 = ret[1];
                return getStringFromWasm0(ret[0], ret[1]);
            } finally {
                wasm.__wbindgen_free(deferred1_0, deferred1_1, 1);
            }
        }
        /**
         * For a `width` x `height` photo of `area` (empty when the answer names no wall).
         * @param {number} width
         * @param {number} height
         * @param {string} area
         */
        constructor(width, height, area) {
            const val2 = +width;
            const val3 = +height;
            const ptr0 = passStringToWasm0(area, wasm.__wbindgen_malloc, wasm.__wbindgen_realloc);
            const len0 = WASM_VECTOR_LEN;
            const ret = wasm.sharescene_new(val2, val3, ptr0, len0);
            this.__wbg_ptr = ret;
            ShareSceneFinalization.register(this, this.__wbg_ptr, this);
            return this;
        }
    }
    if (Symbol.dispose) ShareScene.prototype[Symbol.dispose] = ShareScene.prototype.free;
    exports.ShareScene = ShareScene;

    /**
     * Most matching spots Carry by picks takes.
     * @returns {number}
     */
    function carry_max_picks() {
        const ret = wasm.carry_max_picks();
        return ret >>> 0;
    }
    exports.carry_max_picks = carry_max_picks;

    /**
     * Fewest matching spots Carry by picks needs (`climbid_engine_lines::carry`).
     * @returns {number}
     */
    function carry_min_picks() {
        const ret = wasm.carry_min_picks();
        return ret >>> 0;
    }
    exports.carry_min_picks = carry_min_picks;

    /**
     * The editable line for a dense one (`climbid_engine_lines::editable`).
     *
     * `points` is `[x0, y0, x1, y1, ...]` in photo fractions; `hidden[i]` is 1
     * when the segment after point `i` is hidden. Gives `[n, x0, y0, ..., a0, b0,
     * ...]`: the number of points, the points, then the hidden ranges as index
     * pairs. Empty when fewer than two points lie inside the photo.
     * @param {Float64Array | number[]} points
     * @param {Uint8Array | number[]} hidden
     * @returns {Float64Array}
     */
    function editable(points, hidden) {
        let ptr0, len0, ptr1, len1;
        try {
            ptr0 = passArrayF64ToWasm0(points, wasm.__wbindgen_malloc);
            len0 = WASM_VECTOR_LEN;
            ptr1 = passArray8ToWasm0(hidden, wasm.__wbindgen_malloc);
            len1 = WASM_VECTOR_LEN;
        } catch (e) {
            if (ptr1) { wasm.__wbindgen_free(ptr1, len1 * 1, 1); }
            if (ptr0) { wasm.__wbindgen_free(ptr0, len0 * 8, 8); }
            throw e;
        }
        const ret = wasm.editable(ptr0, len0, ptr1, len1);
        var v3 = getArrayF64FromWasm0(ret[0], ret[1]).slice();
        wasm.__wbindgen_free(ret[0], ret[1] * 8, 8);
        return v3;
    }
    exports.editable = editable;

    /**
     * What a photo's EXIF says (`climbid_engine_topo::exif::read`, issue 185), the
     * reader the server uses: JSON `{"orientation", "gps": [lat, lng] | null,
     * "taken_at": {year, month, day, hour, minute, second, millis,
     * offset_minutes} | null}`. Give it the start of the file; EXIF sits in the
     * first 64 KB of a JPEG.
     * @param {Uint8Array | number[]} bytes
     * @returns {string}
     */
    function exif(bytes) {
        let deferred2_0;
        let deferred2_1;
        try {
            const ptr0 = passArray8ToWasm0(bytes, wasm.__wbindgen_malloc);
            const len0 = WASM_VECTOR_LEN;
            const ret = wasm.exif(ptr0, len0);
            deferred2_0 = ret[0];
            deferred2_1 = ret[1];
            return getStringFromWasm0(ret[0], ret[1]);
        } finally {
            wasm.__wbindgen_free(deferred2_0, deferred2_1, 1);
        }
    }
    exports.exif = exif;

    /**
     * Great-circle metres between two GPS points (`climbid_engine_topo::geo::metres`).
     * @param {number} lat_a
     * @param {number} lng_a
     * @param {number} lat_b
     * @param {number} lng_b
     * @returns {number}
     */
    function metres(lat_a, lng_a, lat_b, lng_b) {
        const ret = wasm.metres(lat_a, lng_a, lat_b, lng_b);
        return ret;
    }
    exports.metres = metres;
    function __wbg_get_imports() {
        const import0 = {
            __proto__: null,
            __wbg_Error_208446807d0d1e30: function(arg0, arg1) {
                const ret = Error(getStringFromWasm0(arg0, arg1));
                return ret;
            },
            __wbg___wbindgen_throw_4c88d8bf264fd984: function(arg0, arg1) {
                throw new Error(getStringFromWasm0(arg0, arg1));
            },
            __wbindgen_generic_0000000000000001: function(arg0, arg1) {
                // Cast intrinsic for `Ref(String) -> Externref`.
                const ret = getStringFromWasm0(arg0, arg1);
                return ret;
            },
            __wbindgen_init_externref_table: function() {
                const table = wasm.__wbindgen_externrefs;
                table.set(0, undefined);
                table.set(1024, undefined);
                table.set(1025, null);
                table.set(1026, true);
                table.set(1027, false);
            },
        };
        return {
            __proto__: null,
            "./climbid_engine_lines_wasm_bg.js": import0,
        };
    }

    const CarryPicksFinalization = (typeof FinalizationRegistry === 'undefined')
        ? { register: () => {}, unregister: () => {} }
        : new FinalizationRegistry(ptr => wasm.__wbg_carrypicks_free(ptr, 1));
    const CatalogFinalization = (typeof FinalizationRegistry === 'undefined')
        ? { register: () => {}, unregister: () => {} }
        : new FinalizationRegistry(ptr => wasm.__wbg_catalog_free(ptr, 1));
    const CheckerFinalization = (typeof FinalizationRegistry === 'undefined')
        ? { register: () => {}, unregister: () => {} }
        : new FinalizationRegistry(ptr => wasm.__wbg_checker_free(ptr, 1));
    const EdgeMapFinalization = (typeof FinalizationRegistry === 'undefined')
        ? { register: () => {}, unregister: () => {} }
        : new FinalizationRegistry(ptr => wasm.__wbg_edgemap_free(ptr, 1));
    const RockPiecesFinalization = (typeof FinalizationRegistry === 'undefined')
        ? { register: () => {}, unregister: () => {} }
        : new FinalizationRegistry(ptr => wasm.__wbg_rockpieces_free(ptr, 1));
    const ShareSceneFinalization = (typeof FinalizationRegistry === 'undefined')
        ? { register: () => {}, unregister: () => {} }
        : new FinalizationRegistry(ptr => wasm.__wbg_sharescene_free(ptr, 1));

    function getArrayF64FromWasm0(ptr, len) {
        ptr = ptr >>> 0;
        return getFloat64ArrayMemory0().subarray(ptr / 8, ptr / 8 + len);
    }

    let cachedFloat64ArrayMemory0 = null;
    function getFloat64ArrayMemory0() {
        if (cachedFloat64ArrayMemory0 === null || cachedFloat64ArrayMemory0.byteLength === 0) {
            cachedFloat64ArrayMemory0 = new Float64Array(wasm.memory.buffer);
        }
        return cachedFloat64ArrayMemory0;
    }

    function getStringFromWasm0(ptr, len) {
        ptr = ptr >>> 0;
        return decodeText(getUint8ArrayMemory0().subarray(ptr, ptr + len));
    }

    let cachedUint32ArrayMemory0 = null;
    function getUint32ArrayMemory0() {
        if (cachedUint32ArrayMemory0 === null || cachedUint32ArrayMemory0.byteLength === 0) {
            cachedUint32ArrayMemory0 = new Uint32Array(wasm.memory.buffer);
        }
        return cachedUint32ArrayMemory0;
    }

    let cachedUint8ArrayMemory0 = null;
    function getUint8ArrayMemory0() {
        if (cachedUint8ArrayMemory0 === null || cachedUint8ArrayMemory0.byteLength === 0) {
            cachedUint8ArrayMemory0 = new Uint8Array(wasm.memory.buffer);
        }
        return cachedUint8ArrayMemory0;
    }

    function passArray32ToWasm0(arg, malloc) {
        const ptr = malloc(arg.length * 4, 4) >>> 0;
        getUint32ArrayMemory0().set(arg, ptr / 4);
        WASM_VECTOR_LEN = arg.length;
        return ptr;
    }

    function passArray8ToWasm0(arg, malloc) {
        const ptr = malloc(arg.length * 1, 1) >>> 0;
        getUint8ArrayMemory0().set(arg, ptr / 1);
        WASM_VECTOR_LEN = arg.length;
        return ptr;
    }

    function passArrayF64ToWasm0(arg, malloc) {
        const ptr = malloc(arg.length * 8, 8) >>> 0;
        getFloat64ArrayMemory0().set(arg, ptr / 8);
        WASM_VECTOR_LEN = arg.length;
        return ptr;
    }

    function passStringToWasm0(arg, malloc, realloc) {
        if (realloc === undefined) {
            const buf = cachedTextEncoder.encode(arg);
            const ptr = malloc(buf.length, 1) >>> 0;
            getUint8ArrayMemory0().subarray(ptr, ptr + buf.length).set(buf);
            WASM_VECTOR_LEN = buf.length;
            return ptr;
        }

        let len = arg.length;
        let ptr = malloc(len, 1) >>> 0;

        const mem = getUint8ArrayMemory0();

        let offset = 0;

        for (; offset < len; offset++) {
            const code = arg.charCodeAt(offset);
            if (code > 0x7F) break;
            mem[ptr + offset] = code;
        }
        if (offset !== len) {
            if (offset !== 0) {
                arg = arg.slice(offset);
            }
            ptr = realloc(ptr, len, len = offset + arg.length * 3, 1) >>> 0;
            const view = getUint8ArrayMemory0().subarray(ptr + offset, ptr + len);
            const ret = cachedTextEncoder.encodeInto(arg, view);

            offset += ret.written;
            ptr = realloc(ptr, len, offset, 1) >>> 0;
        }

        WASM_VECTOR_LEN = offset;
        return ptr;
    }

    function takeFromExternrefTable0(idx) {
        const value = wasm.__wbindgen_externrefs.get(idx);
        wasm.__externref_table_dealloc(idx);
        return value;
    }

    let cachedTextDecoder = new TextDecoder('utf-8', { ignoreBOM: true });
    cachedTextDecoder.decode();
    function decodeText(bytes) {
        return cachedTextDecoder.decode(bytes);
    }

    const cachedTextEncoder = new TextEncoder();

    if (!('encodeInto' in cachedTextEncoder)) {
        cachedTextEncoder.encodeInto = function (arg, view) {
            const buf = cachedTextEncoder.encode(arg);
            view.set(buf);
            return {
                read: arg.length,
                written: buf.length
            };
        };
    }

    let WASM_VECTOR_LEN = 0;

    let wasmModule, wasmInstance, wasm;
    function __wbg_finalize_init(instance, module) {
        wasmInstance = instance;
        wasm = instance.exports;
        wasmModule = module;
        cachedFloat64ArrayMemory0 = null;
        cachedUint32ArrayMemory0 = null;
        cachedUint8ArrayMemory0 = null;
        wasm.__wbindgen_start();
        return wasm;
    }

    async function __wbg_load(module, imports) {
        if (typeof Response === 'function' && module instanceof Response) {
            if (!module.ok) {
                throw new Error(`failed to fetch Wasm: ${module.status} ${module.statusText} fetching '${module.url}'`);
            }

            if (typeof WebAssembly.instantiateStreaming === 'function') {
                try {
                    return await WebAssembly.instantiateStreaming(module, imports);
                } catch (e) {
                    const validResponse = expectedResponseType(module.type);

                    if (validResponse && module.headers.get('Content-Type') !== 'application/wasm') {
                        console.warn("`WebAssembly.instantiateStreaming` failed because your server does not serve Wasm with `application/wasm` MIME type. Falling back to `WebAssembly.instantiate` which is slower. Original error:\n", e);

                    } else { throw e; }
                }
            }

            const bytes = await module.arrayBuffer();
            return await WebAssembly.instantiate(bytes, imports);
        } else {
            const instance = await WebAssembly.instantiate(module, imports);

            if (instance instanceof WebAssembly.Instance) {
                return { instance, module };
            } else {
                return instance;
            }
        }

        function expectedResponseType(type) {
            switch (type) {
                case 'basic': case 'cors': case 'default': return true;
            }
            return false;
        }
    }

    function initSync(module) {
        if (wasm !== undefined) return wasm;


        if (module !== undefined) {
            if (Object.getPrototypeOf(module) === Object.prototype) {
                ({module} = module)
            } else {
                console.warn('using deprecated parameters for `initSync()`; pass a single object instead')
            }
        }

        const imports = __wbg_get_imports();
        if (!(module instanceof WebAssembly.Module)) {
            module = new WebAssembly.Module(module);
        }
        const instance = new WebAssembly.Instance(module, imports);
        return __wbg_finalize_init(instance, module);
    }

    let __wbg_init_promise;
    async function __wbg_init(module_or_path) {
        if (wasm !== undefined) return wasm;
        if (__wbg_init_promise === undefined) {
            __wbg_init_promise = __wbg_init_once(module_or_path);
            __wbg_init_promise.catch(() => { __wbg_init_promise = undefined; });
        }
        return __wbg_init_promise;
    }

    async function __wbg_init_once(module_or_path) {

        if (module_or_path !== undefined) {
            if (Object.getPrototypeOf(module_or_path) === Object.prototype) {
                ({module_or_path} = module_or_path)
            } else {
                console.warn('using deprecated parameters for the initialization function; pass a single object instead')
            }
        }

        if (module_or_path === undefined && script_src !== undefined) {
            module_or_path = script_src.replace(/\.js$/, "_bg.wasm");
        }
        const imports = __wbg_get_imports();

        if (typeof module_or_path === 'string' || (typeof Request === 'function' && module_or_path instanceof Request) || (typeof URL === 'function' && module_or_path instanceof URL)) {
            module_or_path = fetch(module_or_path);
        }

        const { instance, module } = await __wbg_load(await module_or_path, imports);

        return __wbg_finalize_init(instance, module);
    }

    return Object.assign(__wbg_init, { initSync }, exports);
})({ __proto__: null });
