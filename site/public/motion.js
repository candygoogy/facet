// The studio is in millimetres, with Z up. The caps and Topre sliders
// move independently of the fixed switch housings on the keyboard.
(() => {
  const view = document.querySelector('.visual');
  const canvas = view.querySelector('canvas');
  const still = view.querySelector('img');
  const story = document.querySelector('.story');
  const captions = [...story.querySelectorAll('article')];
  const steps = [...story.querySelectorAll('.steps a')];
  const line = story.querySelector('.step-line path');
  const next = story.querySelector('.next');
  const rail = story.querySelector('.rail');
  const mobile = matchMedia('(max-width:900px), (pointer:coarse) and (max-height:500px)');
  const reduced = matchMedia('(prefers-reduced-motion: reduce)');
  // Timings are distance along the scroll path. Give the panel a still
  // interval on the display and the clipboard a settled frame before exit.
  const pullExtra = .25;
  const zoomStart = .916, zoomEnd = 1.285;
  const liftStart = 1.326, liftEnd = 1.623;
  const {duration,deskStop,scrollLength,scrollAt,sceneAt} = storyTiming;
  // The next wheel notch after the clipboard should move the page immediately.
  const stops = [0, .29, .41, deskStop, 1.305, duration];
  const boundaries = [0, .177, .349, .678, 1.055, 1.46];
  const clamp = x => Math.max(0, Math.min(1, x));
  function ease(t, a, b) {
    const x = clamp((t - a) / (b - a));
    return x * x * (3 - 2 * x);
  }

  // Flatten the peak speed while retaining a soft start and stop.
  function cameraEase(t, start, end) {
    const u = ease(t, start, end);
    return u + .24*u*(1-u)*(1-2*u);
  }

  function decode64(encoded) {
    if (Uint8Array.fromBase64) return Uint8Array.fromBase64(encoded);
    const raw = atob(encoded);
    const bytes = new Uint8Array(raw.length);
    for (let i=0;i<raw.length;i++) bytes[i]=raw.charCodeAt(i);
    return bytes;
  }

  async function inflate(encoded) {
    const bytes = decode64(encoded);
    // Let the browser decompress the mesh while the screen textures decode.
    if (window.DecompressionStream) {
      const stream = new Blob([bytes]).stream().pipeThrough(new DecompressionStream('gzip'));
      return new Response(stream).arrayBuffer();
    }
    return window.FacetThree.gunzipSync(bytes).buffer;
  }

  const unzigzag = u => (u >>> 1) ^ -(u & 1);
  // Building the scene takes several hundred milliseconds on a slow phone.
  // Return to the event loop between its steps so taps and scrolling are
  // handled in between.
  const pause = () => window.scheduler?.yield ? scheduler.yield() : new Promise(resolve => setTimeout(resolve));

  // Vertices are numbered by first use. Each triangle usually shares an edge
  // with one of the last 15 edges, so it needs a byte and at most one new
  // vertex. A new vertex completes the parallelogram across that edge and its
  // normal and surface start from the edge's first vertex. The 16-bit
  // positions, Int8 normals and surface bytes are exact after decoding.
  function decodeMesh(count, tris, codes, extra, lo, hi, nrm, surf) {
    const P = new Uint16Array(3*count), N = new Int8Array(3*count), S = new Uint8Array(5*count);
    const I = new (count > 65535 ? Uint32Array : Uint16Array)(3*tris);
    const edgeA = new Int32Array(16), edgeB = new Int32Array(16), across = new Int32Array(16);
    const recent = new Int32Array(16);
    let head = 0, last = 0, next = 0, c = 0, e = 0;
    function vertex(i, a, b, o) {
      for (let k = 0; k < 3; k++) {
        const j = 3*i+k;
        const guess = o >= 0 ? P[3*a+k] + P[3*b+k] - P[3*o+k] : i ? P[j-3] : 0;
        P[j] = guess + unzigzag(lo[j] | hi[j] << 8);
        N[j] = (a >= 0 ? N[3*a+k] : i ? N[j-3] : 0) + unzigzag(nrm[j]);
      }
      const from = a >= 0 ? a : i - 1;
      for (let k = 0; k < 5; k++) S[5*i+k] = (from >= 0 ? S[5*from+k] : 0) + surf[5*i+k];
    }
    function read(code, a, b, o) {
      let v;
      if (code === 0) vertex(v = next++, a, b, o);
      else if (code < 15) return recent[(last - code + 16) & 15];
      else {
        let back = 0, shift = 0, byte;
        do { byte = extra[e++]; back |= (byte & 127) << shift; shift += 7; } while (byte & 128);
        v = next - 1 - back;
      }
      recent[last] = v;
      last = (last + 1) & 15;
      return v;
    }
    for (let t = 0; t < 3*tris; t += 3) {
      const code = codes[c++];
      let x, y, z;
      if (code < 0xf0) {
        const slot = (head - 1 - (code >> 4) + 16) & 15;
        x = edgeB[slot]; y = edgeA[slot];
        z = read(code & 15, x, y, across[slot]);
      } else {
        const pair = codes[c++];
        x = read(pair & 15, -1, -1, -1);
        y = read(pair >> 4, x, -1, -1);
        z = read(codes[c++], x, -1, -1);
      }
      I[t] = x; I[t+1] = y; I[t+2] = z;
      edgeA[head] = x; edgeB[head] = y; across[head] = z; head = (head + 1) & 15;
      edgeA[head] = y; edgeB[head] = z; across[head] = x; head = (head + 1) & 15;
      edgeA[head] = z; edgeB[head] = x; across[head] = y; head = (head + 1) & 15;
    }
    return {P, N, S, I};
  }

  async function unpack([layout, encoded], T) {
    const bytes = new Uint8Array(await inflate(encoded));
    const entries = Object.entries(layout);
    // Streams are grouped by kind across the parts: connectivity, then low
    // and high position bytes, normals and surface.
    const sizes = entries.map(([, [count, tris, codes, extra]]) => [codes, extra, 3*count, 3*count, 3*count, 5*count]);
    const streams = entries.map(() => []);
    let offset = 0;
    for (let k = 0; k < 6; k++) {
      sizes.forEach((size, i) => { streams[i][k] = bytes.subarray(offset, offset += size[k]); });
    }
    const parts = {};
    for (const [i, [name, [count, tris, , , min, span, center]]] of entries.entries()) {
      if (i) await pause();
      const {P, N, S, I} = decodeMesh(count, tris, ...streams[i]);
      const geometry = new T.BufferGeometry();
      const positions = new Float32Array(P.length);
      for (let j = 0; j < P.length; j++) positions[j] = min[j%3] + span[j%3] * P[j] / 65535;
      geometry.setAttribute('position', new T.BufferAttribute(positions, 3));
      geometry.setAttribute('normal', new T.BufferAttribute(N, 3, true));
      const attributes = new T.InterleavedBuffer(S, 5);
      geometry.setAttribute('finish', new T.InterleavedBufferAttribute(attributes, 4, 0, true));
      geometry.setAttribute('occlusion', new T.InterleavedBufferAttribute(attributes, 1, 4, true));
      geometry.setIndex(new T.BufferAttribute(I, 1));
      parts[name] = {geometry, center};
    }
    return parts;
  }

  const shellVertex = `
    attribute vec4 finish;
    attribute float occlusion;
    varying vec3 localPoint;
    varying vec4 surface;
    varying vec3 normalW, positionW;
    varying float shade;
    void main() {
      localPoint = position;
      positionW = (modelMatrix * vec4(position,1.)).xyz;
      normalW = mat3(modelMatrix) * normal;
      shade = occlusion;
      surface = finish;
      gl_Position = projectionMatrix * viewMatrix * vec4(positionW,1.);
    }`;
  // A broad softbox on the left, a narrow rim behind the hardware and a
  // separate reflection on machined edges. Inputs and output use sRGB.
  const shellFragment = `
    varying vec3 localPoint;
    varying vec3 normalW, positionW;
    varying vec4 surface;
    varying float shade;
    uniform float reveal, seated, keycap, cable, keyboard, mechanism;
    uniform vec3 caps[3];

    // Project the cap footprint away from the softbox. As the cap descends
    // the penumbra contracts and the contact shadow deepens.
    float capShadow(vec3 cap, float halfWidth) {
      float h = cap.z + 4. - positionW.z;
      vec2 offset = positionW.xy - cap.xy - vec2(.32, -.18)*h;
      vec2 q = abs(offset) - vec2(halfWidth-1.6, 7.);
      float edge = length(max(q,0.)) + min(max(q.x,q.y),0.) - 1.5;
      float blur = .9 + .55*max(h,0.);
      float cover = 1.-smoothstep(-blur,blur,edge);
      return cover*smoothstep(-1.,3.,h)/(1.+.0017*h*h);
    }
    uniform vec3 paper;
    void main() {
      vec3 n=normalize(normalW), eye=normalize(cameraPosition-positionW);
      vec3 reflected=reflect(-eye,n);
      float metal=surface.a;
      float key=max(0., dot(n, normalize(vec3(-.72,.35,1.))));
      float fill=max(0., dot(n, normalize(vec3(.8,-.4,.36))));
      float soft=.666+.165*n.z+.187*key+.135*fill;
      float gloss=pow(max(0., dot(reflected,normalize(vec3(-.37,.52,.9)))),6.);
      float strip=exp(-pow(abs(reflected.x+.32)*4.7,2.))*smoothstep(-.1,.7,reflected.z);
      float rim=pow(1.-clamp(dot(n,eye),0.,1.),4.);
      float ao=mix(shade,1.,keycap*(1.-seated)*.94);
      vec3 rgb=surface.rgb*soft*ao*(1.-metal*.12);
      rgb+=ao*(gloss*(.048+metal*.245) + strip*(.016+metal*.19) + rim*(.066+.145*metal));
      if (keyboard > .5) {
        if (keycap < .5) {
          float shadow = capShadow(caps[0],11.5) + capShadow(caps[1],21.) + capShadow(caps[2],9.);
          rgb *= 1.-min(.46,shadow*.34);
        }
        // A narrow reflection along the polished sleeve, a broad one on PBT.
        float edgeLight = pow(max(0.,dot(reflected,normalize(vec3(-.72,.24,.63)))),20.);
        float edgeStrip = exp(-abs(reflected.x+.73)*18.) * smoothstep(.08,.72,reflected.z);
        rgb += ao * (edgeLight*.042 + mechanism*(edgeLight*.105 + edgeStrip*.13));
        if (mechanism < .5) {
          // Grain is fixed to the moulded plastic and fades at desk scale.
          vec3 pos = localPoint*3.8;
          float detail = 1.-smoothstep(.65,1.9,length(fwidth(pos)));
          vec3 cell = fract(floor(pos)*vec3(.1031,.1030,.0973));
          cell += dot(cell,cell.yxz+33.33);
          float grain = fract((cell.x+cell.y)*cell.z)-.5;
          rgb += grain*.036*detail*smoothstep(.35,.68,surface.g);
        }
      }
      float grain=fract(52.982*fract(dot(gl_FragCoord.xy,vec2(.06711056,.00583715))))-.5;
      rgb+=grain*.007;
      float visibility=reveal*(1.-cable*smoothstep(220.,320.,positionW.y));
      gl_FragColor=vec4(mix(paper,rgb,visibility),1.);
    }`;

  const planeVertex = `
    varying vec2 coord;
    void main(){
      coord=uv;
      gl_Position=projectionMatrix*modelViewMatrix*vec4(position,1.);
    }`;
  const oledFragment = `
    varying vec2 coord;
    uniform sampler2D terrain, tools, toolbar, cursor;
    uniform float freeze, travel, choose, reveal, cut, lift, approach;
    uniform vec3 paper;

    const vec2 screen = vec2(1360.,764.);
    const vec2 extent = vec2(1360.,632.);
    const vec2 center = vec2(680.,398.);
    vec3 screenAt(vec2 px) {
      float aa=max(.65,fwidth(px.x)*.58);
      vec2 p=px-center;
      vec2 box=abs(p)-extent*.5;
      float edge=max(box.x,box.y);
      vec3 rgb=texture2D(terrain,vec2(.5)+p/extent*vec2(1.,-1.)).rgb;
      if(cut>.5) return rgb;

      float row=px.y-(px.y>398.?632.:0.);
      vec3 ui=texture2D(tools,vec2(px.x/1360.,row/132.)).rgb;
      rgb=mix(rgb,ui,smoothstep(-aa,aa,edge));
      vec2 anchor=vec2(728.,443.);
      vec2 tip=mix(vec2(924.,523.),anchor,approach);
      tip.y-=16.*sin(3.141593*approach);
      vec4 arrow=texture2D(cursor,.5+(px-tip-vec2(15.,21.))/vec2(44.,52.));
      rgb=mix(rgb,arrow.rgb,arrow.a*(1.-freeze));
      float selected=choose*(1.-smoothstep(.0,.19,lift));
      rgb*=1.-freeze*.53*(1.-selected*(1.-step(0.,edge)));
      float stroke=1.-smoothstep(1.7-aa,1.7+aa,abs(edge+1.));
      rgb=mix(rgb,vec3(.96,.97,1.),selected*stroke);
      float alpha=freeze*(1.-smoothstep(0.,.21,lift));
      vec2 bar=px-vec2(680.,42.-9.*(1.-freeze));
      vec4 icon=texture2D(toolbar,vec2(.5)+bar/vec2(492.,94.));
      rgb=mix(rgb,icon.rgb,icon.a*alpha);
      vec2 pointer=mix(anchor,vec2(949.,492.),travel);
      pointer.y-=20.*sin(3.141593*travel);
      vec2 d=abs(px-pointer);
      float crosshair=max(min(d.x,d.y)-1.9,max(d.x,d.y)-15.);
      rgb=mix(rgb,vec3(.05),alpha*(1.-smoothstep(1.6-aa,1.6+aa,crosshair)));
      return mix(rgb,vec3(1.),alpha*(1.-smoothstep(-aa,aa,crosshair)));
    }

    void main() {
      vec2 point=vec2(coord.x,1.-coord.y);
      if(cut<.5) {
        gl_FragColor=vec4(mix(paper,screenAt(point*screen),reveal),1.);
        return;
      }
      // The image leaves the display at its original scale, invisible margin included.
      vec2 p=(point-.5)*(extent+vec2(208.));
      vec2 q=abs(p)-extent*.5;
      float r=21.*lift;
      float dist=length(max(q+r,0.))+min(max(q.x,q.y)+r,0.)-r;
      float aa=max(.55,.55*fwidth(p.x));
      float coverage=1.-smoothstep(-aa,aa,dist);
      vec2 b=abs(p-vec2(0.,23.)*lift)-extent*.5+29.;
      float penumbra=8.+26.*lift;
      float shadow=.23*(1.-smoothstep(-penumbra,penumbra*2.,length(max(b,0.))+min(max(b.x,b.y),0.)-29.));
      vec3 card=screenAt(center+clamp(p,-extent*.5+.5,extent*.5-.5));
      card=mix(card,vec3(.77,.8,.86),smoothstep(-3.,-1.,dist)*.41*lift);
      gl_FragColor=vec4(mix(vec3(.045,.065,.10),card,coverage),max(coverage,shadow*smoothstep(0.,.38,lift)));
    }
`;

  // Local tangent plane in metres. Only the terrain pass rotates. Once Facet
  // freezes the view, both the Odyssey and the copy sample the same frame.
  function makeTerrain(T, renderer, relief, data) {
    // Each height is predicted from its left, upper and upper-left
    // neighbours. Low bytes of the zigzag residuals come first.
    const bytes = new Uint8Array(data);
    const count = bytes.length/2, n = Math.sqrt(count);
    const h = new Int32Array(count);
    const field = new T.PlaneGeometry(15200,15200,n-1,n-1);
    // The terrain shader reads only positions and UVs.
    field.deleteAttribute('normal');
    const pos = field.attributes.position.array;
    // Sample a wider apron beyond the close-up to cover the full orbit.
    const extend=x=>x+Math.sign(x)*Math.max(0,(Math.abs(x)-5500)/2100)**2*3550;
    for (let i=0;i<count;i++) {
      const x=i%n, guess=i<n ? (x ? h[i-1] : 0) : x ? h[i-1]+h[i-n]-h[i-n-1] : h[i-n];
      h[i]=(guess+unzigzag(bytes[i]|bytes[i+count]<<8))<<16>>16;
      pos[3*i]=extend(pos[3*i]);
      pos[3*i+1]=extend(pos[3*i+1]);
      pos[3*i+2]=h[i]*.5;
    }
    const reliefScene = new T.Scene();
    const eye = new T.PerspectiveCamera();
    const orbit = {value:0};
    const material = new T.ShaderMaterial({
      uniforms:{relief:{value:relief},orbit},
      vertexShader:`
        uniform float orbit;
        varying vec2 surface;
        varying float altitude, depthM;
        void main(){
          surface=uv;
          altitude=position.z;
          float bearing=mix(.125,-.38,orbit);
          vec2 dir=vec2(sin(bearing),cos(bearing));
          vec2 right=vec2(-dir.y,dir.x);
          float ground=dot(dir,position.xy);
          float z=(altitude-3121.)*1.12;
          float angle=mix(.695,.511,orbit);
          float y=z*cos(angle)-ground*sin(angle);
          depthM=ground*cos(angle)+z*sin(angle);
          float w=1.-depthM/22000.;
          float halfWidth=mix(4090.,3650.,orbit);
          vec2 offset=vec2(-.178,.205);
          vec2 ortho=vec2(dot(position.xy,right),y*1360./632.)/halfWidth;
          gl_Position=vec4(ortho+w*offset,-depthM/19000.,w);
        }`,
      fragmentShader:`
        uniform sampler2D relief;
        varying vec2 surface;
        varying float altitude, depthM;
        void main() {
          vec3 rock=texture2D(relief,vec2(surface.x,1.-surface.y)).rgb;
          float slope=max(.05,fwidth(altitude));
          float d=abs(mod(altitude+50.,100.)-50.)/slope;
          float major=1.-step(50.,abs(mod(altitude+250.,500.)-250.));
          float line=(1.-smoothstep(.0,1.15+major*.4,d))*(1.-smoothstep(24.,62.,slope));
          rock=mix(rock,vec3(1.,.98,.86),line*(.20+.13*major));
          float haze=smoothstep(-500.,6700.,-depthM);
          vec3 sky=mix(vec3(.54,.65,.79),vec3(.818,.878,.928),haze);
          rock=mix(rock,sky,.04+.9*haze);
          gl_FragColor=vec4(rock,1.);
        }`
    });
    const terrain=new T.Mesh(field,material);
    terrain.frustumCulled=false;
    reliefScene.add(terrain);
    const map=new T.WebGLRenderTarget(1360,632,{generateMipmaps:true,minFilter:T.LinearMipmapLinearFilter});
    let last=-1;
    return {
      texture:map.texture,
      async warmup(){ await renderer.compileAsync(reliefScene,eye); },
      update(u){
        if(last===u)return;
        orbit.value=u;
        renderer.setRenderTarget(map);
        renderer.render(reliefScene,eye);
        renderer.setRenderTarget(null);
        last=u;
      }
    };
  }


  async function createScene(gl) {
    const T = window.FacetThree;
    // The screen images stay top row first and the shaders sample them that
    // way. Uploading a decoded image with a flip costs over 100 ms on a slow
    // phone in the frame that first shows the desk; a bitmap decoded off the
    // main thread uploads in about a tenth of that.
    // WebKit draws the edges of bitmaps with alpha slightly differently, so
    // only plain lossy WebP, which has none, becomes a bitmap. The small
    // toolbar and cursor stay image elements.
    const image = async src => {
      let source;
      try {
        const [type, data] = src.slice(5).split(';base64,');
        const bytes = decode64(data);
        if (String.fromCharCode(...bytes.subarray(12, 16)) !== 'VP8 ') throw 0;
        source = await createImageBitmap(new Blob([bytes], {type}),
          {premultiplyAlpha:'none', colorSpaceConversion:'none'});
      } catch {
        source = new Image();
        source.src = src;
        await source.decode();
      }
      const tex = new T.Texture(source);
      tex.flipY = false;
      // The graphics card has it now. If the context is lost, a new scene decodes it again.
      tex.onUpdate = () => source.close?.();
      tex.needsUpdate = true;
      return tex;
    };
    const [parts, heights, relief, tools, toolbar, cursor] = await Promise.all([
      unpack(window.facetHardware, T), inflate(window.facetRelief), ...window.facetScreens.map(image)
    ]);
    await pause();
    const renderer = new T.WebGLRenderer({canvas, context:gl});
    renderer.setClearColor(0, 0);
    const scene = new T.Scene();
    const camera = new T.PerspectiveCamera(26, 1, 3, 5000);
    camera.up.set(0,0,1);
    const paper = new T.Vector3();
    const value = value => ({value});
    const meshes = {};
    const keys = ['win','shift','s'];
    const caps = keys.map(()=>new T.Vector3());
    // Switch travel follows the normal of the inclined plate in Blender.
    const tilt = .056;
    const axisY = Math.sin(tilt), axisZ = Math.cos(tilt);
    for (const [name, {geometry}] of Object.entries(parts)) {
      const mechanism = name==='housings' || name.endsWith('Slider');
      const material = new T.ShaderMaterial({
        vertexShader:shellVertex, fragmentShader:shellFragment, side:T.DoubleSide,
        uniforms:{paper:value(paper), reveal:value(1), seated:value(0),
          caps:value(caps), mechanism:value(+mechanism),
          keyboard:value(+(mechanism || name==='board' || keys.includes(name))),
          keycap:value(+keys.includes(name)), cable:value(+(name==='lead'))}
      });
      const mesh = new T.Mesh(geometry,material);
      scene.add(mesh);
      meshes[name]=mesh;
    }
    const quad = new T.PlaneGeometry(1,1);
    function plane(fragmentShader, uniforms, transparent=false) {
      const mat = new T.ShaderMaterial({vertexShader:planeVertex, fragmentShader, uniforms,
        transparent, depthWrite:!transparent});
      const mesh = new T.Mesh(quad,mat);
      scene.add(mesh);
      return mesh;
    }
    await pause();
    const landscape=makeTerrain(T,renderer,relief,heights);
    const screenUniforms = {
      terrain:value(landscape.texture), tools:value(tools),
      toolbar:value(toolbar), cursor:value(cursor), approach:value(0), freeze:value(0),travel:value(0),choose:value(0),lift:value(0),paper:value(paper)};
    const display = plane(oledFragment,{...screenUniforms, reveal:value(0),cut:value(0)});
    display.position.set(0,10.43,329.45);
    display.rotation.x=Math.PI/2-.033;
    display.scale.set(592.4,332.76,1);
    const crop = plane(oledFragment,{...screenUniforms,reveal:value(1),cut:value(1)},true);
    const shadowFragment = `
      varying vec2 coord;
      uniform vec2 extent;
      uniform float blur, radius, strength;
      void main(){
        vec2 p=abs((coord-.5)*(extent+blur*6.))-extent*.5+radius;
        float d=length(max(p,0.))+min(max(p.x,p.y),0.)-radius;
        float alpha=1.-smoothstep(-blur,blur*2.7,d);
        gl_FragColor=vec4(.08,.095,.13,alpha*strength);
      }`;
    function shadow(w,h,r,b,x,y,z) {
      const m = plane(shadowFragment,{extent:value(new T.Vector2(w,h)),blur:value(b),radius:value(r),strength:value(0)},true);
      m.scale.set(w+b*6,h+b*6,1);
      m.position.set(x,y,z);
      return m;
    }
    const contact=[
      [shadow(364,135,6,6,-49,-213,0),.24,'board'],[shadow(360,126,12,22,-43,-219,-.1),.115,'board'],
      [shadow(74,114,35,7,277,-206,0),.23,'mouse'],[shadow(77,116,34,17,283,-210,-.1),.125,'mouse'],
      [shadow(247,217,46,16,2,75,-.1),.16,'monitor'],[shadow(292,237,56,30,9,83,-.2),.08,'monitor']
    ];
    const under = [21,40,17].map(w=>shadow(w,14,4,5,0,0,0));
    const start=[[-39,-4.5,4.65],[-.5,0,7.2],[36.4,4,10.8]];
    const attitudes=[[-.012,-.038,-.045],[-.027,.023,.012],[.046,-.093,.092]];
    const reveal=(mesh,a)=>{
      mesh.visible=a>.001;
      mesh.material.uniforms.reveal.value=a;
    };
    let frameTop=0, bufferWidth, bufferHeight, pixelRatio;
    function resize(){
      const w=view.clientWidth,h=view.clientHeight,tall=canvas.clientHeight;
      if(!w||!h||!tall)return;
      // Both setters clear the canvas, even when the size is unchanged.
      const ratio=Math.min(2,devicePixelRatio,Math.sqrt(1850000/(w*tall)));
      if (ratio !== pixelRatio) {
        renderer.setPixelRatio(ratio);
        pixelRatio=ratio;
      }
      if (w !== bufferWidth || tall !== bufferHeight) {
        renderer.setSize(w,tall,false);
        bufferWidth=w;
        bufferHeight=tall;
      }
      // On phones the canvas reaches above the frame, into the space short captions
      // leave. The camera frames the scene as before and shows more of it there.
      frameTop=h-tall;
      camera.setViewOffset(w,h,0,frameTop,w,tall);
    }
    function draw(t,raise) {
      if(camera.view)camera.view.offsetY=frameTop+raise;
      const a=ease(t,0,.29), dock=ease(t,.103,.293), rise=ease(t,.061,.274);
      const board=ease(t,.09,.235);
      const pull=cameraEase(t,.421,.632+pullExtra);
      const desk=ease(pull,.19,.86);
      const approach=cameraEase(t,zoomStart,zoomEnd);
      const lift=cameraEase(t,liftStart,liftEnd);
      const disappear=1-ease(lift,.08,.91);
      const foreground=1-ease(approach,.23,.8);
      const dark=document.documentElement.dataset.theme==='dark';
      if(dark)paper.set(.071,.078,.09);
      else paper.set(.9255,.9333,.9412);
      const base=-178, center=-244;
      const boardZ=-69*(1-rise);
      const boardOpacity=board*foreground;
      meshes.board.position.z=meshes.housings.position.z=boardZ;
      reveal(meshes.board,boardOpacity);
      reveal(meshes.housings,boardOpacity);
      for(let j=0;j<3;j++){
        const key=keys[j],mesh=meshes[key],dest=parts[key].center;
        // Win clears the front of the wide Shift cap before crossing it.
        // Line the stems up before the last vertical part of the drop.
        const seat=ease(t,.112+.009*j,.232+.013*j);
        const row=j===0 ? ease(t,.012,.126) : seat;
        const fall=ease(t,.149+.01*j,.27+.012*j);
        const depth=3.78*(ease(t,.326+.022*j,.369+.021*j)-ease(t,.451+.006*j,.51+.006*j));
        const slider=meshes[key+'Slider'];
        const travelY=axisY*depth, travelZ=-axisZ*depth;
        slider.position.set(0,travelY,boardZ+travelZ);
        reveal(slider,boardOpacity);
        const [x,y,z]=start[j],[rx,ry,rz]=attitudes[j];
        const high=1-fall;
        mesh.position.set(dest[0]*seat+(base+x)*(1-seat),
          dest[1]*row+(center+y)*(1-row)+travelY,
          dest[2]+high*(z+40)+Math.sin(seat*Math.PI)*(5+j*1.7)+travelZ);
        mesh.rotation.set(rx*(1-seat),
          (ry+(1-j)*.16*Math.sin(seat*Math.PI))*(1-seat),rz*(1-seat)+(j-1)*.14*Math.sin(Math.PI*seat));
        caps[j].copy(mesh.position);
        mesh.material.uniforms.seated.value=fall;
        reveal(mesh,foreground);
        under[j].position.set(mesh.position.x+1.6,mesh.position.y-.5,mesh.position.z-z-2);
        under[j].material.uniforms.strength.value=(1-board)*.21;
        under[j].visible=board<1;
      }
      reveal(meshes.mouse,desk*foreground);
      reveal(meshes.lead,desk*foreground);
      reveal(meshes.monitor,desk*disappear);
      for(const [m,opacity,name] of contact) {
        const amount=meshes[name].material.uniforms.reveal.value;
        m.visible=amount>.001;
        m.material.uniforms.strength.value=amount*opacity;
        if(name==='board')m.position.z=meshes.board.position.z-.08;
      }
      reveal(display,desk*disappear);
      // Exposure is instantaneous. Only the dimmer, toolbar and pointer continue.
      const shutter=1.112;
      if(desk>0) landscape.update(ease(Math.min(t,shutter),.7,1.29)/ease(shutter,.7,1.29));
      screenUniforms.approach.value=ease(t,.915,1.103);
      screenUniforms.freeze.value=ease(t,shutter,1.178);
      screenUniforms.travel.value=ease(t,1.154,1.293);
      screenUniforms.choose.value=ease(t,1.184,1.265);
      screenUniforms.lift.value=lift;

      // Project the centre and each axis of the 1360 x 632 viewport out of
      // the tilted screen. Only the transparent shadow margin extends past it.
      const ux=592.4/1360, uy=332.76/764;
      crop.visible=lift>0;
      crop.position.set(0,10.43-16*uy*Math.sin(.033)-.25-76*lift,
        329.45-16*uy*Math.cos(.033)-13*lift);
      crop.rotation.x=display.rotation.x;
      const scale=1+.05*lift;
      crop.scale.set(1568*ux*scale,840*uy*scale,1);

      // Interpolate framing logarithmically to keep the retreat from the keys even.
      const press=ease(t,.27,.428)*(1-pull);
      const yaw=-.335-.125*a+.174*pull+.286*approach+.056*press;
      const pitch=.69+.235*a-.523*pull-.369*approach-.108*press;
      const pan=pull*(.57+.43*pull);
      const cx=base-6*a+184*pan, cy=center-3*a+197*pan+60.8*approach-5*Math.sin(Math.PI*a);
      const cz=74-48*dock+185*pull+118.45*approach-46*Math.sin(Math.PI*pull);
      // The transparent opening still uses this exact 124:72 camera gate.
      const width=(124+25*a+9*Math.sin(a*Math.PI))*Math.pow(945/149,pull)*Math.pow(698/945,approach)*(1+.12*lift);
      const height=(72+26*a)*Math.pow(679/98,pull)*Math.pow(413/679,approach)*(1+.12*lift);
      const span=Math.max(height,width/camera.aspect)*(1-.078*press);
      // Preserve the still's perspective as well as its size, even if the
      // canvas is narrower than the render. Blend into the existing dolly.
      const framing=88+(span-88)*a;
      camera.zoom=framing/span;
      const radius=framing/(2*Math.tan(13*Math.PI/180));
      camera.near=radius*.11;
      camera.far=radius+1800;
      camera.updateProjectionMatrix();
      camera.position.set(cx+radius*Math.sin(yaw)*Math.cos(pitch),
        cy-radius*Math.cos(yaw)*Math.cos(pitch),cz+radius*Math.sin(pitch));
      camera.lookAt(cx,cy,cz);
      renderer.render(scene,camera);
    }
    resize();
    // Include the transparent selection plane before the first scroll.
    // It uses a different shader program from the opaque monitor.
    await Promise.all([renderer.compileAsync(scene,camera),landscape.warmup()]);
    // Upload the screen images while the page is idle, not in the frame
    // that first shows the desk. Nothing is drawn, so the canvas keeps
    // its frame.
    function prepare() {
      for (const texture of [relief, tools, toolbar, cursor]) renderer.initTexture(texture);
    }
    return {draw,resize,prepare,dispose:()=>renderer.dispose()};
  }

  const stage = story.querySelector('.stage');
  const header = document.querySelector('header');
  const posters = ['shortcut','desk-board','desk-board','desk-map','map-selected','map-copied'];
  const widths = {shortcut:1612, 'desk-board':1088, 'desk-map':1590, 'map-selected':1690, 'map-copied':1690};
  let positions, raises, dip, glide, lastFine = -Infinity;
  let scene, pending = false, lost = false, frame, lastTime, active = -1;
  let start, end, distance, stageHeight, stageWidth, offset;
  let target = 0, progress = 0, velocity = 0;
  let resizePending = false, exit = 0;
  let offscreen = false, place = 0, jump = null, keys, trace, marked = -1, wrap = 0, way = 1;

  // One line marks the current step. It unwinds from the old number, runs along the bottom
  // to the new one and wraps round it, always as long as one outline.
  // From the middle of a number's bottom edge once round it.
  function outline(s) {
    const {half,round:r} = keys, side = 2*(half-r);
    const turn = (dx,dy) => 'a' + [r,r,0,0,+(s < 0),s*dx*r,dy*r].join(' ');
    return 'h' + s*side/2 + turn(1,-1) + 'v' + -side + turn(-1,-1) +
      'h' + -s*side + turn(-1,1) + 'v' + side + turn(1,1) + 'h' + s*side/2;
  }
  // The points of the present path between two lengths, in either direction.
  function retrace(from, to) {
    const count = Math.ceil(Math.abs(to-from)) || 1;
    return Array.from({length:count+1},(_,i) => {
      const {x,y} = line.getPointAtLength(from+(to-from)*i/count);
      return x + ' ' + y;
    }).join('L');
  }
  function drawLine(path) {
    line.setAttribute('d',path);
    line.style.strokeDasharray = keys.length + ' 9999';
    trace?.cancel();
    // The last outline on the path is where the line comes to rest.
    wrap = Math.max(0,line.getTotalLength()-keys.length);
    line.style.strokeDashoffset = -wrap;
  }
  function restLine() {
    drawLine('M' + keys.centres[Math.max(0,marked)] + ' ' + keys.bottom + outline(1));
  }
  function measureKeys() {
    const area = steps[0].parentElement.getBoundingClientRect();
    const boxes = steps.map(el => el.firstElementChild.getBoundingClientRect());
    const half = boxes[0].width/2 - 1, round = boxes[0].width*.3 - 1;
    const now = {half, round, bottom:boxes[0].bottom-area.top-1, length:8*(half-round)+2*Math.PI*round,
      centres:boxes.map(box => box.left-area.left+box.width/2)};
    if (JSON.stringify(now) === JSON.stringify(keys)) return;
    keys = now;
    restLine();
  }
  function moveLine(index) {
    if (index === marked) return;
    const {centres,bottom,length} = keys, last = marked;
    marked = index;
    if (last < 0 || reduced.matches) return restLine();
    let x = centres[last], s = Math.sign(index-last), path = 'M' + x + ' ' + bottom + outline(s);
    if (trace?.playState === 'running') {
      // Keep what is on screen and lead its front to the new number. A front already on
      // its way round the old one finishes the outline, or goes back the way it came.
      const from = -parseFloat(getComputedStyle(line).strokeDashoffset), front = from+length;
      path = 'M' + retrace(from,front);
      if (front > wrap) path += 'L' + retrace(front,s === way ? wrap+length : wrap);
      else {
        x = line.getPointAtLength(front).x;
        s = Math.sign(centres[index]-x) || s;
      }
    }
    way = s;
    drawLine(path + 'H' + centres[index] + outline(s));
    trace = line.animate([{strokeDashoffset:0},{strokeDashoffset:-wrap}],
      {duration:1300,easing:'cubic-bezier(.4,.1,.15,1)'});
  }
  function caption(t) {
    const index = boundaries.findLastIndex(p => p <= t);
    if (active !== index) {
      moveLine(index);
      captions.forEach((el,i) => {
        el.inert = i !== index;
      });
      steps.forEach((el,i) => {
        if (index === i) el.setAttribute('aria-current','step');
        else el.removeAttribute('aria-current');
      });
      const destination = steps[index+1];
      next.href = destination?.hash || '#features';
      next.ariaDescription = destination?.dataset.name ?? null;
      next.querySelector('span').textContent = ['Scroll to explore','Press the keys','See the setup','Select the map','Copy the map','Explore features'][index];
      next.querySelector('.short').textContent = destination ? 'Next' : 'Features';
      if (!scene) {
        if (still.dataset.pose !== posters[index]) {
          // Phones and 1x screens take the 1200 px copy. The desk board is smaller than that.
          // Always name the new picture in srcset first: without one, WebKit loads the old src again.
          const name = posters[index], small = widths[name] > 1200 ? 'media/' + name + '-1200.webp 1200w, ' : '';
          still.srcset = small + 'media/' + name + '.webp ' + widths[name] + 'w';
          still.src = 'media/' + name + '.webp';
        }
        still.dataset.pose = posters[index];
        view.classList.toggle('still-scene', index !== 0);
      }
      view.classList.toggle('still-map', !scene && index >= 3);
      active = index;
    }
    view.classList.toggle('copied', t >= liftEnd);
  }

  // On phones, the desk and the copied map sit midway between their caption and the
  // links under the frame, not in a frame sized for the longest caption.
  function raised(t) {
    const [desk,select,copied] = raises;
    // It dips while the monitor comes in, to bring the whole of it under the caption.
    return desk*ease(t,.7,.9) - dip*(ease(t,.5,.66)-ease(t,.73,.9)) + (select-desk)*cameraEase(t,zoomStart,zoomEnd)
      + (copied-select)*cameraEase(t,liftStart,liftEnd);
  }
  function measureRaises() {
    for (const el of captions) el.hidden = false;
    const room = view.querySelector('canvas').clientHeight - view.clientHeight;
    dip = room*.35;
    raises = captions.slice(3).map(el => Math.max(0, Math.min(room,
      (view.offsetTop - el.offsetTop - el.offsetHeight - 20) / 2)));
  }

  function cancelGlide() {
    glide = null;
  }
  function wheel(event) {
    if (phone.matches || !positions || reduced.matches || event.defaultPrevented || !event.cancelable ||
        event.ctrlKey || event.metaKey || event.altKey || event.shiftKey ||
        header.classList.contains('open')) return;

    // Keep an entire precision gesture native, including its faster middle.
    const {deltaMode, deltaX, deltaY, timeStamp} = event;
    if (deltaX || !deltaY || (deltaMode === 0 &&
        (Math.abs(deltaY) < 40 || timeStamp - lastFine < 160))) {
      lastFine = timeStamp;
      cancelGlide();
      return;
    }

    // Count successive notches from the requested stop, even mid-flight.
    // Allow a pixel for browsers that round anchor positions differently.
    const y = scrollY;
    if (y < start - 1 || y > positions.at(-1) + 1) return;
    const base = glide?.y === y ? glide.to : y;
    const to = deltaY > 0 ? positions.find(p => p > base + 1)
                          : positions.findLast(p => p < base - 1);
    if (to === undefined) {
      // Excess ticks must not restart a fast roll from an intermediate frame.
      if (Math.abs(base - y) > 1) event.preventDefault();
      return;
    }
    event.preventDefault();
    const travel = Math.abs(to - y) * scrollLength / distance;
    glide = {from:y, y, to, at:performance.now(), ms:Math.min(1050, 170 + 1300 * travel)};
    schedule();
  }
  function advance(now) {
    // A scrollbar drag, native scroll or navigation always takes precedence.
    if (scrollY !== glide.y) return cancelGlide();
    const u = clamp((now - glide.at) / glide.ms);
    // The camera and spring already ease the motion. Keep the middle steady.
    const f = .7*u + .3*ease(u,0,1);
    scrollTo({top:glide.from + (glide.to - glide.from)*f, behavior:'instant'});
    glide.y = scrollY;
    if (u === 1) cancelGlide();
    scroll();
  }

  function tick(now) {
    if (glide) advance(now);
    frame = 0;
    if (phone.matches) return;
    // Exact critically damped spring, in seconds, so fast reversals preserve velocity.
    const dt = Math.min(.09,Math.max(0,(now-lastTime)/1000));
    lastTime = now;
    const elapsed = progress*duration;
    const pull = ease(elapsed,.41,.5)*(1-ease(elapsed,.8,stops[3]));
    const zoom = ease(elapsed,zoomStart,zoomStart+.07)*(1-ease(elapsed,zoomEnd-.07,zoomEnd));
    const copy = ease(elapsed,liftStart,liftStart+.05)*(1-ease(elapsed,liftEnd-.05,liftEnd));
    const damping = 19-5*(pull+zoom+copy);
    const error = progress-target, v = velocity+damping*error;
    const decay = Math.exp(-damping*dt);
    progress = target+(error+v*dt)*decay;
    velocity = (velocity-v*damping*dt)*decay;
    if (Math.abs(progress-target)<.00003 && Math.abs(velocity)<.001) {
      progress = target;
      velocity = 0;
    }
    const t = clamp(progress)*duration;
    caption(t);
    const raise = raised(t);
    view.style.setProperty('--raise',raise+'px');
    // Where the mist over the top of the picture ends, down the frame. It thickens as
    // the camera leaves the keys, so the monitor comes out of it instead of a cut edge.
    view.style.setProperty('--mist',.08+.34*ease(t,.46,.6)-.62*ease(t,.67,.82));
    if (offscreen) return;
    if (scene) {
      // Apply a real resize in the same frame that paints the new picture.
      if (resizePending) {
        scene.resize();
        resizePending=false;
      }
      scene.draw(t,raise);
      if (!view.classList.contains('ready')) view.classList.add('ready');
    }
    if (glide || progress!==target || velocity) frame=requestAnimationFrame(tick);
  }
  function schedule() {
    if (!frame) {
      lastTime = performance.now();
      frame = requestAnimationFrame(tick);
    }
  }
  function fadeStage(amount) {
    if (exit === amount) return;
    exit = amount;
    view.style.opacity = 1-ease(amount,.16,.56);
    const opacity = 1-ease(amount,.32,.76);
    rail.style.setProperty('--rail-opacity',opacity);
    rail.classList.toggle('faded',opacity === 0);
  }
  function scroll() {
    if (phone.matches || !positions) return;
    // How far the reader is through the intro, to find the same spot in a new layout.
    // Past the last stop, the stage scrolls away over the rest of its height.
    // Rounding must not add up when the window is dragged through many sizes.
    const along = ((positions.find(y => Math.abs(y-scrollY) <= 1) ?? scrollY)-start)/distance;
    const pastLast = clamp((scrollY-start-distance)/stageHeight);
    if (!reduced.matches) place = scrollY >= end ? 0 : along <= 1 ? along : 1+pastLast;
    fadeStage(mobile.matches && !reduced.matches ? pastLast : 0);
    const value = reduced.matches ? 0 : sceneAt(clamp((scrollY-start)/distance)*scrollLength)/duration;
    const past = scrollY >= end;
    if(value===target && past===offscreen) return;
    target=value;
    offscreen=past;
    if (past) {
      progress=target;
      velocity=0;
    }
    schedule();
  }
  const stickyOffset = () => Math.max(0,-parseFloat(getComputedStyle(stage).top)||0);
  function measure() {
    // WebKit can lay out the static phone intro before the media query
    // changes. Its collapsed scroll range must not move the page off the top.
    if (phone.matches || getComputedStyle(stage).position === 'static') return;
    offset=stickyOffset();
    const before=[start,distance].join();
    measureRaises();
    measureKeys();
    start=story.getBoundingClientRect().top+scrollY+offset;
    end=start-offset+story.offsetHeight;
    stageWidth=stage.offsetWidth;
    stageHeight=stage.offsetHeight;
    distance=Math.max(1,story.offsetHeight-stageHeight);
    // On very short screens the stage itself scrolls before it sticks.
    rail.classList.toggle('pinned',offset === 0);
    rail.style.setProperty('--last-stop',start + distance + 'px');
    positions = stops.map(t => start + distance*(scrollAt(t)/scrollLength));
    for(const [i,mark] of [...story.querySelectorAll('.mark')].entries())
      mark.style.top=(positions[i+1]-start+offset)+'px';
    const moved = before !== [start,distance].join();
    // A jump under way ends at its step, not where the change caught it.
    if (moved && jump) jump.scrollIntoView({behavior:'instant'});
    else if (moved && place > 0) {
      cancelGlide();
      scrollTo({top:reduced.matches ? start : start + Math.min(1,place)*distance +
        Math.max(0,place-1)*stageHeight,behavior:'instant'});
      place = 0;
    }
    scroll();
    // Phone browser bars trigger repeated resizes with the same scroll stops.
    // Preserve the spring during that gesture. Desktop resizes settle as before.
    if (!glide && (moved || !mobile.matches)) {
      progress=target;
      velocity=0;
    }
    resizePending=true;
    schedule();
  }
  function script(src) {
    return new Promise((resolve, reject) => {
      const element = document.createElement('script');
      element.src = src;
      element.onload = resolve;
      element.onerror = reject;
      document.head.append(element);
    });
  }
  async function load() {
    if (phone.matches || scene || pending || reduced.matches) return;
    pending=true;
    lost=false;
    let gl;
    try {
      gl=canvas.getContext('webgl2',{alpha:true,antialias:true,powerPreference:'high-performance'});
      if (!gl) return;
      await Promise.all([
        // The build renames both by content, so this file always gets the mesh
        // layout and the renderer it was written for.
        window.FacetThree || script('media/three.js'),
        window.facetHardware || script('media/hardware.js')
      ]);
      if (phone.matches || gl.isContextLost() || reduced.matches) return;
      const built=await createScene(gl);
      // The context can go while the scene is built. The stills stay then.
      if (lost) return built.dispose();
      scene=built;
      active=-1;
      measure();
      const current=scene;
      const idle=window.requestIdleCallback ? f=>requestIdleCallback(f,{timeout:1000}) : f=>setTimeout(f,200);
      idle(()=>{
        if(scene===current)scene.prepare();
      });
    } catch (error) {
      console.warn('Using the stills for the shortcut sequence.',error);
    } finally {
      pending=false;
      // It also came back meanwhile: build again.
      if (lost && !gl.isContextLost()) load();
    }
  }
  canvas.addEventListener('webglcontextlost',event=>{
    event.preventDefault();
    lost=true;
    const old=scene;
    scene=null;
    old?.dispose();
    active=-1;
    view.classList.remove('ready');
    schedule();
  });
  canvas.addEventListener('webglcontextrestored', load);
  stage.addEventListener('wheel',wheel,{passive:false});
  header.addEventListener('wheel',wheel,{passive:false});
  for (const type of ['pointerdown','keydown','click','resize'])
    addEventListener(type,cancelGlide);
  let jumpTimer;
  for (const link of [...steps,next]) link.addEventListener('click',() => {
    // Two jumps can target the same step. Only the latest may expire it.
    clearTimeout(jumpTimer);
    jump = document.querySelector(link.hash);
    jumpTimer = setTimeout(() => { jump = null; },1500);
  });
  for (const type of ['scrollend','wheel','pointerdown','keydown'])
    addEventListener(type,() => { jump = null; },{passive:true});
  addEventListener('scroll',scroll,{passive:true});
  addEventListener('resize',() => {
    // Update the scroll stops before a link can jump in the new layout.
    // A moving toolbar alone leaves all these measurements unchanged.
    if (!mobile.matches || stage.offsetWidth !== stageWidth || stage.offsetHeight !== stageHeight ||
        story.offsetHeight !== stageHeight + distance || stickyOffset() !== offset) return measure();
    resizePending=true;
    schedule();
  });
  phone.addEventListener('change',() => {
    cancelGlide();
    // Cancel a native jump to a step the phone layout just hid, even
    // when the first scroll event hasn't reached the page yet.
    if (phone.matches && jump?.matches('.mark')) scrollTo({top:0,behavior:'instant'});
    jump = null;
    place = 0;
    if (phone.matches) {
      captions[0].inert = false;
      active = -1;
      progress = target = velocity = 0;
    } else {
      measure();
      load();
    }
  });
  const sizes = new ResizeObserver(measure);
  for (const el of [story, stage, view, canvas, rail, ...captions]) sizes.observe(el);
  new MutationObserver(schedule).observe(document.documentElement,{attributes:true,attributeFilter:['data-theme']});
  reduced.addEventListener('change',()=>{ cancelGlide(); measure(); load(); });
  measure();
  // Defer the model when a direct link opens well below the story.
  const warmup = new IntersectionObserver(entries => {
    if (!entries.at(-1).isIntersecting) return;
    warmup.disconnect();
    requestAnimationFrame(load);
  }, {rootMargin:'480px'});
  warmup.observe(story);
})();
