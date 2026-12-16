//! Tiny in-memory Modbus TCP slave for end-to-end demos. 1024 coils, 1024
//! discrete inputs, 1024 holding registers, 1024 input registers, all zeroed.
//! A request outside the configured bank fails before any value changes.

use std::future;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use tokio::net::TcpListener;
use tokio_modbus::prelude::*;
use tokio_modbus::server::tcp::{accept_tcp_connection, Server};
use tokio_modbus::server::Service;

const ADDR_SPACE: usize = 1024;

#[derive(Clone)]
pub struct DemoSlave {
    coils: Arc<Mutex<Vec<bool>>>,
    discrete_inputs: Arc<Mutex<Vec<bool>>>,
    holding_registers: Arc<Mutex<Vec<u16>>>,
    input_registers: Arc<Mutex<Vec<u16>>>,
}

impl Default for DemoSlave {
    fn default() -> Self {
        Self::new()
    }
}

impl DemoSlave {
    pub fn new() -> Self {
        Self {
            coils: Arc::new(Mutex::new(vec![false; ADDR_SPACE])),
            discrete_inputs: Arc::new(Mutex::new(vec![false; ADDR_SPACE])),
            holding_registers: Arc::new(Mutex::new(vec![0u16; ADDR_SPACE])),
            input_registers: Arc::new(Mutex::new(vec![0u16; ADDR_SPACE])),
        }
    }

    /// Exposed for ergonomics — handy when seeding discrete-input patterns
    /// or peeking from inside the same process.
    pub fn coils(&self) -> Arc<Mutex<Vec<bool>>> {
        Arc::clone(&self.coils)
    }
    pub fn discrete_inputs(&self) -> Arc<Mutex<Vec<bool>>> {
        Arc::clone(&self.discrete_inputs)
    }
    pub fn holding_registers(&self) -> Arc<Mutex<Vec<u16>>> {
        Arc::clone(&self.holding_registers)
    }
    pub fn input_registers(&self) -> Arc<Mutex<Vec<u16>>> {
        Arc::clone(&self.input_registers)
    }

    fn handle(&self, req: Request<'_>) -> Result<Response, ExceptionCode> {
        match req {
            Request::ReadCoils(a, n) => Ok(Response::ReadCoils(read(&self.coils, a, n, 2000)?)),
            Request::ReadDiscreteInputs(a, n) => Ok(Response::ReadDiscreteInputs(read(
                &self.discrete_inputs,
                a,
                n,
                2000,
            )?)),
            Request::ReadHoldingRegisters(a, n) => Ok(Response::ReadHoldingRegisters(read(
                &self.holding_registers,
                a,
                n,
                125,
            )?)),
            Request::ReadInputRegisters(a, n) => Ok(Response::ReadInputRegisters(read(
                &self.input_registers,
                a,
                n,
                125,
            )?)),
            Request::WriteSingleCoil(a, value) => {
                write(&self.coils, a, &[value], 1)?;
                Ok(Response::WriteSingleCoil(a, value))
            }
            Request::WriteSingleRegister(a, value) => {
                write(&self.holding_registers, a, &[value], 1)?;
                Ok(Response::WriteSingleRegister(a, value))
            }
            Request::MaskWriteRegister(a, and_mask, or_mask) => {
                let mut regs = self.holding_registers.lock().unwrap();
                let word = regs
                    .get_mut(usize::from(a))
                    .ok_or(ExceptionCode::IllegalDataAddress)?;
                *word = (*word & and_mask) | (or_mask & !and_mask);
                Ok(Response::MaskWriteRegister(a, and_mask, or_mask))
            }
            Request::WriteMultipleCoils(a, values) => {
                write(&self.coils, a, &values, 1968)?;
                Ok(Response::WriteMultipleCoils(a, values.len() as u16))
            }
            Request::WriteMultipleRegisters(a, values) => {
                write(&self.holding_registers, a, &values, 123)?;
                Ok(Response::WriteMultipleRegisters(a, values.len() as u16))
            }
            _ => Err(ExceptionCode::IllegalFunction),
        }
    }
}

fn range(address: u16, len: usize, max: usize) -> Result<std::ops::Range<usize>, ExceptionCode> {
    if !(1..=max).contains(&len) {
        return Err(ExceptionCode::IllegalDataValue);
    }
    let start = usize::from(address);
    Ok(start..start + len)
}

fn read<T: Copy>(
    bank: &Mutex<Vec<T>>,
    address: u16,
    len: u16,
    max: usize,
) -> Result<Vec<T>, ExceptionCode> {
    let range = range(address, len.into(), max)?;
    bank.lock()
        .unwrap()
        .get(range)
        .map(<[T]>::to_vec)
        .ok_or(ExceptionCode::IllegalDataAddress)
}

fn write<T: Copy>(
    bank: &Mutex<Vec<T>>,
    address: u16,
    values: &[T],
    max: usize,
) -> Result<(), ExceptionCode> {
    let range = range(address, values.len(), max)?;
    bank.lock()
        .unwrap()
        .get_mut(range)
        .ok_or(ExceptionCode::IllegalDataAddress)?
        .copy_from_slice(values);
    Ok(())
}

impl Service for DemoSlave {
    type Request = Request<'static>;
    type Response = Response;
    type Exception = ExceptionCode;
    type Future = future::Ready<Result<Self::Response, Self::Exception>>;

    fn call(&self, req: Self::Request) -> Self::Future {
        future::ready(self.handle(req))
    }
}

/// Binds a Modbus TCP slave on `addr` and serves forever. Cancelable by
/// dropping the future.
pub async fn run_demo_slave(addr: SocketAddr, slave: DemoSlave) -> std::io::Result<()> {
    serve_demo_slave(TcpListener::bind(addr).await?, slave).await
}

/// Serve an already bound listener so the IDE can publish the actual
/// address, including the port selected by the kernel.
pub async fn serve_demo_slave(listener: TcpListener, slave: DemoSlave) -> std::io::Result<()> {
    tracing::info!(addr = %listener.local_addr()?, "demo modbus slave listening");
    let server = Server::new(listener);
    let on_connected = move |stream, socket_addr| {
        // Each accepted connection gets its own clone of the slave handle
        // (the underlying state is Arc'd so all clones share storage).
        let slave = slave.clone();
        async move {
            let new_service = move |_addr| Ok::<_, std::io::Error>(Some(slave.clone()));
            accept_tcp_connection(stream, socket_addr, new_service)
        }
    };
    server
        .serve(&on_connected, |e| {
            tracing::warn!(%e, "modbus connection error");
        })
        .await
}
