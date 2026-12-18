use super::*;
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;

async fn session(stream: TcpStream, idle: Duration) -> Result<()> {
    stream.set_nodelay(true)?;
    let mut ws = timeout(Duration::from_secs(10), accept_async(stream)).await??;
    let block = handshake(&mut ws, None).await?;
    let (out, queue) = mpsc::channel(queue_capacity());
    let (tx, mut frames) = mpsc::channel(queue_capacity());
    let mut flows = Flows::new();
    let mut jobs = Jobs::new();
    let mut network = JoinSet::new();
    network.spawn(transport(ws, queue, tx, Duration::from_secs(60)));

    let mut last = 0;
    loop {
        tokio::select! {
            Some(r)=network.join_next()=>return r?,
            Some(done)=jobs.join_next()=>{finish(done,&mut flows,&out).await?;}
            Some(frame)=frames.recv()=>{
                if frame.id==0{continue;}
                if matches!(frame.op,TCP|UDP){
                    let Incoming{id,op,data}=frame;
                    ensure!(id>last,"reused flow ID");
                    last=id;
                    let addr:SocketAddr=std::str::from_utf8(&data)?.parse()?;
                    ensure!(addr.is_ipv4() && addr.port()!=0,"bad target");
                    #[cfg(feature="bench-netns")]
                    if let Ok(host)=std::env::var("SZUT_BENCH_HOST"){
                        ensure!(addr.ip().to_string()==host && matches!((op,addr.port()),(TCP,35000)|(UDP,35001)),"outside test fixture");
                    }
                    let rx=register(&mut flows,id);
                    let writer=out.clone();
                    jobs.spawn(async move{(id,serve_flow(block,addr,op,id,rx,&writer,idle).await)});
                }else{dispatch(&mut flows,frame,&out).await?;}
            }
        }
    }
}

pub async fn run(config: szut_config::Server) -> Result<()> {
    let listener = TcpListener::bind(config.listen).await?;
    logging::log(&format!("Listening on {}", listener.local_addr()?));
    let idle = Duration::from_secs(config.udp_idle_secs);
    loop {
        let (stream, peer) = listener.accept().await?;
        tokio::spawn(async move {
            logging::log(&format!("Connected {peer}"));
            if let Err(error) = session(stream, idle).await {
                logging::log(&format!("{peer} {error}"));
            }
        });
    }
}
