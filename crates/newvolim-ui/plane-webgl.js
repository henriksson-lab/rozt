(() => {
  "use strict";

  const states = new WeakMap();
  // One context exists per visible pane. Plane-fragment transport keeps the working set small;
  // bounding each history prevents a 2x2 layout from reserving nearly a GiB of GPU memory.
  const MAX_TEXTURE_BYTES = 128 * 1024 * 1024;

  function shader(gl, kind, source) {
    const value = gl.createShader(kind);
    gl.shaderSource(value, source);
    gl.compileShader(value);
    if (!gl.getShaderParameter(value, gl.COMPILE_STATUS)) {
      throw new Error(gl.getShaderInfoLog(value) || "WebGL shader compilation failed");
    }
    return value;
  }

  function createState(canvas) {
    const gl = canvas.getContext("webgl2", {
      alpha: false,
      antialias: false,
      depth: false,
      // Preserving the back buffer forces costly framebuffer copies on high-DPI displays. At
      // devicePixelRatio=2 this alone reduced cached panning from display cadence to about 10 FPS.
      // The Rust view lifecycle explicitly requests a fresh presentation when focus/layout returns,
      // so retaining an obsolete composited buffer is neither needed nor the source of truth.
      preserveDrawingBuffer: false,
      premultipliedAlpha: true,
    });
    if (!gl) throw new Error("ROZT requires WebGL2 for 2D image panes");
    const vertexSource = `#version 300 es
      precision highp float;
      uniform vec2 screenOrigin;
      uniform vec2 screenU;
      uniform vec2 screenV;
      uniform vec2 viewport;
      uniform vec4 uvRect;
      const vec2 points[4] = vec2[4](vec2(0.,0.),vec2(1.,0.),vec2(0.,1.),vec2(1.,1.));
      out vec2 uv;
      void main() {
        vec2 point = points[gl_VertexID];
        uv = mix(uvRect.xy, uvRect.zw, point);
        vec2 pixel = screenOrigin + screenU * point.x + screenV * point.y;
        gl_Position = vec4(pixel.x / viewport.x * 2. - 1., 1. - pixel.y / viewport.y * 2., 0., 1.);
      }`;
    const intensitySource = `#version 300 es
      precision highp float;
      uniform sampler2D source;
      uniform vec2 windowRange;
      uniform vec3 channelColor;
      uniform float opacity;
      uniform bool inverted;
      in vec2 uv;
      out vec4 outputColor;
      void main() {
        float raw = texture(source, uv).r;
        float span = max(abs(windowRange.y - windowRange.x), 1e-20);
        float value = clamp((raw - windowRange.x) / span, 0., 1.);
        if (inverted) value = 1. - value;
        float alpha = value * opacity;
        outputColor = vec4(channelColor * alpha, alpha);
      }`;
    const uintIntensitySource = `#version 300 es
      precision highp float;
      precision highp usampler2D;
      uniform usampler2D source;
      uniform vec2 windowRange;
      uniform vec3 channelColor;
      uniform float opacity;
      uniform bool inverted;
      in vec2 uv;
      out vec4 outputColor;
      void main() {
        float raw = float(texture(source, uv).r);
        float span = max(abs(windowRange.y - windowRange.x), 1e-20);
        float value = clamp((raw - windowRange.x) / span, 0., 1.);
        if (inverted) value = 1. - value;
        float alpha = value * opacity;
        outputColor = vec4(channelColor * alpha, alpha);
      }`;
    const labelSource = `#version 300 es
      precision highp float;
      precision highp usampler2D;
      uniform usampler2D source;
      uniform float opacity;
      uniform bool outline;
      in vec2 uv;
      out vec4 outputColor;
      bool sameId(uvec2 a, uvec2 b) { return all(equal(a, b)); }
      vec3 identityColor(uvec2 id) {
        uint h = id.x ^ (id.y * 2246822519u);
        h ^= h >> 16; h *= 2246822519u; h ^= h >> 13; h *= 3266489917u; h ^= h >> 16;
        return vec3(float((h >> 0) & 255u), float((h >> 8) & 255u), float((h >> 16) & 255u)) / 255. * .72 + .28;
      }
      void main() {
        ivec2 size = textureSize(source, 0);
        ivec2 at = clamp(ivec2(uv * vec2(size)), ivec2(0), size - 1);
        uvec4 value = texelFetch(source, at, 0);
        uvec2 id = value.xy;
        if (id.x == 0u && id.y == 0u) discard;
        bool boundary = false;
        bool thickBoundary = false;
        for (int y = -2; y <= 2; y++) for (int x = -2; x <= 2; x++) {
          if (x == 0 && y == 0) continue;
          uvec2 other = texelFetch(source, clamp(at + ivec2(x,y), ivec2(0), size - 1), 0).xy;
          bool different = !sameId(id, other);
          thickBoundary = thickBoundary || different;
          if (abs(x) <= 1 && abs(y) <= 1) boundary = boundary || different;
        }
        bool selected = (value.z & 1u) != 0u;
        bool hovered = (value.z & 2u) != 0u;
        vec3 color = selected && thickBoundary ? vec3(1.) : hovered && boundary ? vec3(1., .85, .15) : identityColor(id);
        float alpha = (outline && !boundary && !selected) ? 0.0 : opacity;
        outputColor = vec4(color * alpha, alpha);
      }`;
    function program(fragmentSource, names) {
      const vertex = shader(gl, gl.VERTEX_SHADER, vertexSource);
      const fragment = shader(gl, gl.FRAGMENT_SHADER, fragmentSource);
      const value = gl.createProgram();
      gl.attachShader(value, vertex);
      gl.attachShader(value, fragment);
      gl.linkProgram(value);
      if (!gl.getProgramParameter(value, gl.LINK_STATUS)) {
        throw new Error(gl.getProgramInfoLog(value) || "WebGL program link failed");
      }
      gl.deleteShader(vertex);
      gl.deleteShader(fragment);
      const result = { program: value };
      for (const name of names) result[name] = gl.getUniformLocation(value, name);
      return result;
    }
    const geometry = ["screenOrigin", "screenU", "screenV", "viewport", "uvRect"];
    const intensity = program(intensitySource, [...geometry, "windowRange", "channelColor", "opacity", "inverted"]);
    const uintIntensity = program(uintIntensitySource, [...geometry, "windowRange", "channelColor", "opacity", "inverted"]);
    const label = program(labelSource, [...geometry, "opacity", "outline"]);
    const state = {
      gl,
      intensity,
      uintIntensity,
      label,
      textures: new Map(),
      textureBytes: 0,
      clock: 0,
    };
    states.set(canvas, state);
    canvas.addEventListener("webglcontextlost", event => {
      event.preventDefault();
      states.delete(canvas);
    }, { once: true });
    return state;
  }

  function textureFor(state, tile) {
    const gl = state.gl;
    let cached = state.textures.get(tile.key);
    if (cached) {
      cached.used = ++state.clock;
      return cached.texture;
    }
    // A camera-only redraw may reference the last complete level while the preferred level is
    // loading. Those textures are already resident; after context loss there is no CPU upload in
    // this lightweight redraw, so skip them until the normal data-bearing draw restores them.
    if (!tile.data) return null;
    const texture = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, texture);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);
    if (tile.kind === "label") {
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA32UI, tile.width, tile.height, 0, gl.RGBA_INTEGER, gl.UNSIGNED_INT, tile.data);
    } else if (tile.kind === "intensity-u8") {
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.R8UI, tile.width, tile.height, 0, gl.RED_INTEGER, gl.UNSIGNED_BYTE, tile.data);
    } else if (tile.kind === "intensity-u16") {
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.R16UI, tile.width, tile.height, 0, gl.RED_INTEGER, gl.UNSIGNED_SHORT, tile.data);
    } else if (tile.kind === "intensity-u32") {
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.R32UI, tile.width, tile.height, 0, gl.RED_INTEGER, gl.UNSIGNED_INT, tile.data);
    } else {
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.R32F, tile.width, tile.height, 0, gl.RED, gl.FLOAT, tile.data);
    }
    const bytesPerPixel = tile.kind === "label" ? 16 : tile.kind === "intensity-u8" ? 1 : tile.kind === "intensity-u16" ? 2 : 4;
    const bytes = tile.width * tile.height * bytesPerPixel;
    cached = { texture, bytes, used: ++state.clock };
    state.textures.set(tile.key, cached);
    state.textureBytes += bytes;
    while (state.textureBytes > MAX_TEXTURE_BYTES && state.textures.size > 1) {
      let oldestKey = null;
      let oldestUse = Infinity;
      for (const [key, value] of state.textures) {
        if (key !== tile.key && value.used < oldestUse) {
          oldestKey = key;
          oldestUse = value.used;
        }
      }
      if (oldestKey === null) break;
      const oldest = state.textures.get(oldestKey);
      gl.deleteTexture(oldest.texture);
      state.textureBytes -= oldest.bytes;
      state.textures.delete(oldestKey);
    }
    return texture;
  }

  function draw(canvas, width, height, tiles) {
    const state = states.get(canvas) || createState(canvas);
    const gl = state.gl;
    if (canvas.width !== width) canvas.width = width;
    if (canvas.height !== height) canvas.height = height;
    gl.viewport(0, 0, width, height);
    gl.clearColor(0, 0, 0, 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.enable(gl.BLEND);
    gl.blendEquation(gl.FUNC_ADD);
    gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
    for (const tile of tiles) {
      const unsigned = tile.kind === "intensity-u8" || tile.kind === "intensity-u16" || tile.kind === "intensity-u32";
      const program = tile.kind === "label" ? state.label : unsigned ? state.uintIntensity : state.intensity;
      gl.useProgram(program.program);
      gl.uniform2f(program.viewport, width, height);
      gl.activeTexture(gl.TEXTURE0);
      const texture = textureFor(state, tile);
      if (!texture) continue;
      gl.bindTexture(gl.TEXTURE_2D, texture);
      gl.uniform2f(program.screenOrigin, tile.originX, tile.originY);
      gl.uniform2f(program.screenU, tile.uX, tile.uY);
      gl.uniform2f(program.screenV, tile.vX, tile.vY);
      gl.uniform4f(program.uvRect, ...(tile.uvRect || [0, 0, 1, 1]));
      gl.uniform1f(program.opacity, tile.opacity);
      if (tile.kind === "label") {
        gl.uniform1i(program.outline, tile.outline ? 1 : 0);
      } else {
        gl.uniform2f(program.windowRange, tile.black, tile.white);
        gl.uniform3f(program.channelColor, tile.red, tile.green, tile.blue);
        gl.uniform1i(program.inverted, tile.inverted ? 1 : 0);
      }
      gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
    }
    return { textureBytes: state.textureBytes, textures: state.textures.size };
  }

  function hasTexture(canvas, key) {
    const state = states.get(canvas);
    return !!state && state.textures.has(key);
  }

  window.newvolimPlaneWebGl = { draw, hasTexture };
})();
