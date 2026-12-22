// Shared, dependency-free perspective renderer. +Z points toward the camera.
// Small ring segments, spheres and opaque polyhedron faces share one depth-sorted draw list.
const TAU = Math.PI * 2;
const mix = (a,b,t) => a+(b-a)*t;
const rotate = ([x,y,z],ax,ay,az) => {
  let c=Math.cos(ax),s=Math.sin(ax),v=y*c-z*s; z=y*s+z*c;y=v;
  c=Math.cos(ay);s=Math.sin(ay);v=x*c+z*s;z=-x*s+z*c;x=v;
  c=Math.cos(az);s=Math.sin(az);return [x*c-y*s,x*s+y*c,z];
};
const project = ([x,y,z]) => {const k=450/(450-z);return [128+x*k,128+y*k,k];};
const rgb = (c,k=1,a=1) => `rgba(${c.map(v=>Math.round(Math.min(255,v*k))).join(',')},${a})`;
// Resting aperture radius per state; the module face is 47 units wide at its corners.
const IRIS={listening:26,speaking:22,thinking:17,confirm:24,error:15,unavailable:13};

function render(ctx,size,scene,level,still) {
  const {time:t,angle:a,state,tool,open}=scene;
  const assembly=still?1:scene.assembly;
  const fault=state==='error'||state==='unavailable';
  const ink=state==='confirm'?[255,195,101]:fault?[255,104,115]:[104,214,255];
  const blue=state==='confirm'?[209,124,39]:fault?[200,48,67]:[34,131,224];
  const dark=state==='confirm'?[47,30,18]:fault?[45,19,30]:[10,31,53];
  const list=[];const positions=[];
  const add=(points,fill,stroke,width=1,alpha=1,kind='')=>list.push({points,fill,stroke,width,alpha,z:points.reduce((s,p)=>s+p[2],0)/points.length,kind});
  const ringPoint=(q,r,plane)=>rotate([r*Math.cos(q),r*Math.sin(q),0],...plane).map(v=>v*assembly);
  const planes=[ [mix(1.24+.32*Math.sin(t*.29),.52,open),.22*Math.sin(t*.23),-.38+.24*Math.sin(t*.17)], [mix(1.18+.26*Math.cos(t*.21),.64,open),.18*Math.cos(t*.19),1.05+.28*Math.sin(t*.2)] ];
  for(let j=0;j<2;j++){
    const r=j?83:96,plane=planes[j];
    for(let k=0;k<48;k++){
      const p=ringPoint(k/48*TAU,r,plane),q=ringPoint((k+1)/48*TAU,r,plane);
      if(fault&&k%17<2)continue;
      add([p,q],null,j?ink:blue, j?1.55:2, .48+.46*(p[2]+100)/200,'ring');
      if(k%6===0)add([p,ringPoint(k/48*TAU,r+4,plane)],null,ink,1,.45,'tick');
    }
    for(let k=0;k<(j?1:2);k++){
      const q=a*(j?-.77:1)+k*Math.PI+(j?1.1:0);
      const center=ringPoint(q,r,plane);positions.push(center);
      // Sorted by its near surface, so the stretch of ring inside the sphere stays hidden.
      const r0=Math.max(6.2,2*256/size)*(state==='starting'?assembly:1);
      list.push({points:[center],z:center[2]+r0,kind:'orb',r:r0,glow:.3+.08*Math.sin(t*1.3+j*2+k*3)});
    }
  }
  // Bevelled hexagonal module: front, back, side walls and an inset iris diaphragm.
  const moduleRotation=[.14*Math.sin(t*.31),.2*Math.sin(t*.27),.045*Math.sin(t*.19)];
  const local=v=>rotate(v,...moduleRotation);
  const polar=(q,r,z)=>local([Math.cos(q)*r,Math.sin(q)*r,z]);
  const corner=k=>(k/6-.25)*TAU,FACE=47,FRONT=18;
  const hex=(r,z)=>Array.from({length:6},(_,k)=>polar(corner(k),r,z));
  const back=hex(44,-20),rim=hex(52,6),front=hex(FACE,FRONT);
  add(back,rgb(dark),rgb(blue),1.5,1,'module');
  for(let k=0;k<6;k++){
    const n=(k+1)%6;
    add([back[k],back[n],rim[n],rim[k]],rgb(dark,1.1+(k%3)*.4),rgb(blue,.7),1,1,'module');
    add([rim[k],rim[n],front[n],front[k]],rgb(blue,.3+(k%3)*.11),rgb(blue,1.1),1.3,1,'bevel');
  }
  add(front,rgb(dark),rgb(blue),1.5,1,'module');
  // Everything on the face is coplanar: explicit depths keep the paint order when the module tilts.
  const faceZ=local([0,0,FRONT])[2];
  const inlay=(order,...args)=>{add(...args);list[list.length-1].z=faceZ+order*.01;};
  // Below ~1 device px the blades would vanish in the 52 px mascot.
  const line=w=>Math.max(w,256/size);
  let aperture=scene.iris*mix(.35,1,assembly);
  if(state==='listening')aperture+=level*4;
  if(state==='thinking')aperture+=1.8*Math.sin(t*2.6);
  // Each blade edge runs from a corner to its tangent on the aperture, so opening the iris swings the blades.
  const swing=Math.acos(aperture/FACE),touch=k=>corner(k)+swing;
  for(let k=0;k<6;k++){
    const arc=Array.from({length:7},(_,i)=>polar(touch(k+1)-i/6*TAU/6,aperture,FRONT));
    inlay(1,[front[k],front[(k+1)%6],...arc],rgb(blue,.36+.07*Math.cos(corner(k)+.9)),null,1,1,'blade');
    inlay(2,[front[k],polar(touch(k),aperture,FRONT)],null,ink,line(2.6),.95,'blade');
  }
  const circle=Array.from({length:41},(_,i)=>polar(i/40*TAU,aperture,FRONT));
  inlay(3,circle,rgb(dark,1.1),ink,line(3.2),1,'iris');
  if(state!=='confirm')for(const side of [0,Math.PI]){
    const q=a-1.3+side;inlay(4,[polar(q,aperture-7.5,FRONT),polar(q,aperture-2.5,FRONT)],null,[224,247,255],2,.8,'iris');
  }
  let pulse=1+.035*Math.sin(t*1.4);
  if(state==='listening')pulse=1+level*.65;
  if(state==='thinking')pulse=1+.2*Math.sin(t*5)**2;
  if(state==='speaking')pulse=1+.22*(Math.sin(t*9)*Math.sin(t*3.7)+Math.sin(t*5.3)*.6);
  // While confirming, the core becomes the dot of an exclamation mark inside the iris.
  if(state==='confirm'){pulse=.42;inlay(6,[local([0,-12,FRONT]),local([0,2,FRONT])],null,ink,line(4.5),1,'alert');}
  list.push({points:[local([0,state==='confirm'?10:0,FRONT])],z:faceZ+.05,kind:'core',pulse});
  if(state==='transcribing'){
    const plane=planes[0],q=t*5;
    for(let k=0;k<16;k++)add([ringPoint(q+k*.035,70,plane),ringPoint(q+(k+1)*.035,70,plane)],null,ink,3,k/16,'scan');
  }
  if(state==='tool'&&tool==='web')for(let k=0;k<2;k++){
    const phase=(t*.45+k*.5)%1,r=15+phase*92;
    for(let n=0;n<48;n++)add([ringPoint(n/48*TAU,r,planes[0]),ringPoint((n+1)/48*TAU,r,planes[0])],null,ink,1.8,(1-phase)*.65,'sonar');
  }
  if(state==='tool'&&tool!=='web'){
    const target=positions[1],phase=(t*.8)%1;
    const v=target.map(x=>x*phase);add([[0,0,24],target],null,blue,1,.3,'link');
    list.push({points:[v],z:v[2],kind:'packet'});
  }
  list.sort((a,b)=>a.z-b.z);
  ctx.setTransform(size/256,0,0,size/256,0,0);ctx.clearRect(0,0,256,256);
  const gp=t%2.4,glitch=fault&&!still&&(gp<.3||(gp>1.25&&gp<1.36));
  const hash=n=>{const v=Math.sin(n*12.9898)*43758.5453;return v-Math.floor(v)};const gs=Math.floor(t*28);
  ctx.save();if(glitch)ctx.translate((hash(gs)-.5)*18,(hash(gs+7)-.5)*7);
  ctx.globalAlpha=state==='confirm'?.76+.24*Math.sin(t*2)**2:state==='unavailable'?.72:1;
  const overall=ctx.globalAlpha;
  for(const item of list){
    const pts=item.points.map(project);ctx.globalAlpha=overall*(item.alpha??1);
    if(item.kind==='core'){
      const [x,y,k]=pts[0],r=9*item.pulse*k;
      const halo=ctx.createRadialGradient(x,y,1,x,y,r*2.5);halo.addColorStop(0,rgb(ink,1,.65));halo.addColorStop(1,rgb(ink,1,0));
      ctx.fillStyle=halo;ctx.beginPath();ctx.arc(x,y,r*2.5,0,TAU);ctx.fill();
      const ball=ctx.createRadialGradient(x,y,0,x,y,r);ball.addColorStop(0,'#effbff');ball.addColorStop(.3,rgb(ink));ball.addColorStop(.62,rgb(ink));ball.addColorStop(.72,rgb(blue,1.15));ball.addColorStop(1,rgb(blue,1.15));
      ctx.fillStyle=ball;ctx.beginPath();ctx.arc(x,y,r,0,TAU);ctx.fill();continue;
    }
    if(item.kind==='orb'){
      const [x,y,k]=pts[0],r=item.r*k;
      const halo=ctx.createRadialGradient(x,y,r*.8,x,y,r*2.3);halo.addColorStop(0,rgb(ink,1,item.glow));halo.addColorStop(1,rgb(ink,1,0));
      ctx.fillStyle=halo;ctx.beginPath();ctx.arc(x,y,r*2.3,0,TAU);ctx.fill();
      const ball=ctx.createRadialGradient(x-r*.35,y-r*.4,0,x,y,r);ball.addColorStop(0,'#effbff');ball.addColorStop(.3,rgb(ink));ball.addColorStop(1,rgb(blue,.75));
      ctx.fillStyle=ball;ctx.beginPath();ctx.arc(x,y,r,0,TAU);ctx.fill();continue;
    }
    if(item.kind==='packet'){ctx.fillStyle=rgb(ink);ctx.beginPath();ctx.arc(pts[0][0],pts[0][1],3.2,0,TAU);ctx.fill();continue;}
    ctx.beginPath();pts.forEach(([x,y],i)=>i?ctx.lineTo(x,y):ctx.moveTo(x,y));
    if(item.fill){ctx.closePath();ctx.fillStyle=item.fill;ctx.fill();}
    if(item.stroke){ctx.strokeStyle=Array.isArray(item.stroke)?rgb(item.stroke):item.stroke;ctx.lineWidth=item.width;ctx.stroke();}
  }
  ctx.restore();
  if(glitch){
    // Glitch marcante: fatias horizontais deslocadas, fantasma cromático e piscada.
    const c=ctx.canvas,W=c.width,H=c.height;ctx.save();ctx.setTransform(1,0,0,1,0,0);
    for(let i=0;i<6;i++){const y=hash(gs*3+i)*H,h=H*(.03+hash(gs+i*5)*.09),dx=(hash(gs*7+i)-.5)*W*.22;ctx.drawImage(c,0,y,W,h,dx,y,W,h);}
    ctx.globalCompositeOperation='lighter';ctx.globalAlpha=.45;ctx.drawImage(c,W*.035,0);ctx.drawImage(c,-W*.025,H*.01);
    if(hash(gs+3)<.35){ctx.globalCompositeOperation='destination-out';ctx.globalAlpha=.55;ctx.fillRect(0,0,W,H);}
    ctx.restore();
  }
  scene.positions=positions;scene.drawOrder=list;
}

// `onFrame(now)`: chamado a cada quadro desenhado, para o resto do movimento andar no mesmo relógio.
export function initNodal(root=document,onFrame=()=>{}) {
  const reduced=matchMedia('(prefers-reduced-motion: reduce)');let raf=0,timer=0,last=0,disposed=false;
  const scenes=[...root.querySelectorAll('.nodal')].map(el=>{
    const canvas=document.createElement('canvas');canvas.setAttribute('aria-hidden','true');el.append(canvas);el.dataset.rendered='true';
    const scene={el,canvas,ctx:canvas.getContext('2d',{alpha:true}),time:0,angle:1.3,speed:.22,open:0,iris:20,energy:0,assembly:.3,state:el.dataset.state,tool:el.dataset.tool,visible:false,size:0,frames:0,cpuMs:0,positions:[],drawOrder:[]};
    return scene;
  });
  const active=s=>s.visible&&!s.el.closest('[hidden]')&&document.visibilityState==='visible'&&document.documentElement.dataset.motion!=='paused';
  function draw(s,dt,still=false){
    const before=performance.now();s.state=s.el.dataset.state??'ready';s.tool=s.el.dataset.tool??'action';
    const speed=s.state==='thinking'?1.65:s.state==='transcribing'?.95:s.state==='ready'?.22:.4;
    const blend=1-Math.exp(-dt*2.6);s.speed=mix(s.speed,speed,blend);s.open=mix(s.open,s.state==='listening'?1:0,blend);s.iris=mix(s.iris,IRIS[s.state]??20,1-Math.exp(-dt*6));s.assembly=mix(s.assembly,1,1-Math.exp(-dt*3));
    s.angle+=s.speed*dt;s.time+=dt;
    const level=Number(s.el.style.getPropertyValue('--voice-level')||document.documentElement.style.getPropertyValue('--voice-level'))||0;
    if(s.ctx)render(s.ctx,s.size,s,level,still);s.frames++;s.cpuMs+=performance.now()-before;
  }
  function frame(now){
    raf=0;if(disposed)return;
    const dt=last?Math.min((now-last)/1000,.15):0;
    const moving=scenes.filter(active);
    const interval=moving.every(s=>s.el.dataset.state==='ready')?1000/15:1000/20;
    // Teto de quadros: em telas de alta taxa o rAF chega antes do intervalo; espera o próximo.
    if(moving.length&&last&&now-last<interval-1){raf=requestAnimationFrame(frame);return;}
    for(const s of moving)draw(s,dt);last=now;
    if(moving.length)onFrame(now);
    // Sleep between presentation frames instead of waking on every display refresh.
    if(moving.length&&!reduced.matches)timer=window.setTimeout(()=>{timer=0;raf=requestAnimationFrame(frame)},Math.max(0,interval-8-(performance.now()-now)));
  }
  function sync(){
    if(disposed)return;
    for(const s of scenes){
      const size=Math.round(s.el.getBoundingClientRect().width*Math.min(devicePixelRatio||1,2));
      if(size&&size!==s.size){s.size=size;s.canvas.width=size;s.canvas.height=size;draw(s,0,true);}
      if(s.size&&!s.el.closest('[hidden]')&&(reduced.matches||!active(s)))draw(s,0,true);
    }
    if(reduced.matches||!scenes.some(active)){cancelAnimationFrame(raf);clearTimeout(timer);raf=0;timer=0;last=0;}
    else if(!raf&&!timer){last=0;raf=requestAnimationFrame(frame);}
  }
  const intersection=new IntersectionObserver(entries=>{for(const e of entries){const s=scenes.find(s=>s.el===e.target);if(s)s.visible=e.isIntersecting;}sync();});
  const resize=new ResizeObserver(sync);scenes.forEach(s=>{intersection.observe(s.el);resize.observe(s.el)});
  const observer=new MutationObserver(sync);observer.observe(document.documentElement,{attributes:true,subtree:true,attributeFilter:['data-state','data-tool','data-motion','hidden']});
  document.addEventListener('visibilitychange',sync);reduced.addEventListener('change',sync);sync();
  // Read-only diagnostics for the offline gallery and profiling; no animation controls.
  const diagnostics=()=>({scheduled:!!(raf||timer),reduced:reduced.matches,scenes:scenes.map(s=>({state:s.el.dataset.state,visible:active(s),frames:s.frames,cpuMs:s.cpuMs,angle:s.angle,speed:s.speed,positions:s.positions,drawOrder:s.drawOrder.map(x=>({kind:x.kind,z:x.z}))}))});
  scenes.forEach(s=>{s.el.nodalDiagnostics=diagnostics});
  return ()=>{disposed=true;cancelAnimationFrame(raf);clearTimeout(timer);intersection.disconnect();resize.disconnect();observer.disconnect();document.removeEventListener('visibilitychange',sync);reduced.removeEventListener('change',sync);scenes.forEach(s=>{s.canvas.remove();delete s.el.dataset.rendered;delete s.el.nodalDiagnostics})};
}
